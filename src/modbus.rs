//! Modbus 报文的拆和装。只处理字节，不碰网络和界面。
//!
//! 同一套请求有两种外包装，模拟器两种都认：
//!
//! ```text
//! RTU（透传）： [从机地址][功能码+数据][CRC 2字节]
//! TCP（网关）： [事务号 2][协议号 2 = 0][长度 2][从机地址][功能码+数据]
//! ```
//!
//! 中间的「功能码+数据」叫 PDU，两种包装里完全一样。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    Rtu,
    Tcp { transaction: u16 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub framing: Framing,
    pub unit: u8,
    pub pdu: Vec<u8>,
}

pub fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0xFFFF_u16;
    for &byte in data {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

/// 按请求原来的包装方式，把回复装好
pub fn encode(framing: Framing, unit: u8, pdu: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pdu.len() + 8);
    match framing {
        Framing::Rtu => {
            out.push(unit);
            out.extend_from_slice(pdu);
            out.extend_from_slice(&crc16(&out).to_le_bytes()); // CRC 低字节在前
        }
        Framing::Tcp { transaction } => {
            out.extend_from_slice(&transaction.to_be_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&(pdu.len() as u16 + 1).to_be_bytes());
            out.push(unit);
            out.extend_from_slice(pdu);
        }
    }
    out
}

/// 从源源不断的字节里切出一条条请求。
///
/// 网络不保证「一次收到一整条」：可能只来半条，也可能几条粘在一起，
/// 所以先存进 `buf`，够一条才取出来。
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

/// 在某个位置尝试解析的结果
enum Attempt {
    Done(Request, usize),
    NeedMore,
    No,
}

impl Decoder {
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// 半条数据等太久没有下文，说明是坏数据，丢掉重来
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn next_request(&mut self) -> Option<Request> {
        for start in 0..self.buf.len() {
            let rest = &self.buf[start..];
            // 先试 RTU：有 CRC 校验，对上了就不会认错
            let rtu = try_rtu(rest);
            let attempt = match rtu {
                Attempt::Done(..) => rtu,
                _ => match (try_tcp(rest), rtu) {
                    (done @ Attempt::Done(..), _) => done,
                    (Attempt::NeedMore, _) | (_, Attempt::NeedMore) => Attempt::NeedMore,
                    _ => Attempt::No,
                },
            };
            match attempt {
                Attempt::Done(request, used) => {
                    self.buf.drain(..start + used);
                    return Some(request);
                }
                Attempt::NeedMore => {
                    self.buf.drain(..start);
                    return None;
                }
                Attempt::No => {} // 这个位置不是开头，往后挪一个字节再试
            }
        }
        self.buf.clear();
        None
    }
}

/// 请求 PDU 应有的长度。`Ok(None)` 表示字节还不够判断，`Err` 表示不认识这个功能码
fn pdu_len(pdu: &[u8]) -> Result<Option<usize>, ()> {
    match pdu.first() {
        None => Ok(None),
        Some(1..=6) => Ok(Some(5)),
        Some(0x0F | 0x10) => Ok(pdu.get(5).map(|&bytes| 6 + usize::from(bytes))),
        Some(_) => Err(()),
    }
}

fn try_rtu(b: &[u8]) -> Attempt {
    let len = match pdu_len(&b[1..]) {
        Ok(Some(pdu)) => pdu + 3,
        Ok(None) => return Attempt::NeedMore,
        // 不认识的功能码没法知道长度：如果剩下的整段 CRC 正确，就当成一条
        Err(()) => b.len(),
    };
    if b.len() < len {
        return Attempt::NeedMore;
    }
    if len < 4 || crc16(&b[..len - 2]).to_le_bytes() != b[len - 2..len] {
        return Attempt::No;
    }
    let request = Request { framing: Framing::Rtu, unit: b[0], pdu: b[1..len - 2].to_vec() };
    Attempt::Done(request, len)
}

fn try_tcp(b: &[u8]) -> Attempt {
    // 逐段核对，已经收到的部分只要不符合就能马上排除
    if b.iter().skip(2).take(2).any(|&x| x != 0) {
        return Attempt::No;
    }
    if b.len() < 6 {
        return Attempt::NeedMore;
    }
    let len = usize::from(u16::from_be_bytes([b[4], b[5]]));
    if !(2..=254).contains(&len) {
        return Attempt::No;
    }
    // 头里写的长度要和功能码对得上，避免把半条 RTU 误认成 TCP
    match pdu_len(b.get(7..).unwrap_or_default()) {
        Ok(Some(pdu)) if pdu + 1 != len => return Attempt::No,
        Ok(None) if b.len() >= 6 + len => return Attempt::No,
        _ => {}
    }
    if b.len() < 6 + len {
        return Attempt::NeedMore;
    }
    let request = Request {
        framing: Framing::Tcp { transaction: u16::from_be_bytes([b[0], b[1]]) },
        unit: b[6],
        pdu: b[7..6 + len].to_vec(),
    };
    Attempt::Done(request, 6 + len)
}

/// 把请求翻译成人话，显示在通讯记录里
pub fn describe(pdu: &[u8]) -> String {
    let word = |i: usize| pdu.get(i..i + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]));
    let name = match pdu.first() {
        Some(1) => "读线圈",
        Some(2) => "读离散输入",
        Some(3) => "读保持寄存器",
        Some(4) => "读输入寄存器",
        Some(5) => return format!("写线圈 {} = {}", word(1), u8::from(word(3) != 0)),
        Some(6) => return format!("写寄存器 {} = {}", word(1), word(3)),
        Some(0x0F) => "写多个线圈",
        Some(0x10) => "写多个寄存器",
        Some(code) => return format!("不支持的功能码 0x{code:02X}"),
        None => return "空请求".into(),
    };
    format!("{name} {} 起 {} 个", word(1), word(3))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 读 1 号从机，地址 0 起 2 个保持寄存器
    const READ: [u8; 8] = [0x01, 0x03, 0x00, 0x00, 0x00, 0x02, 0xC4, 0x0B];

    fn rtu(unit: u8, pdu: &[u8]) -> Vec<u8> {
        encode(Framing::Rtu, unit, pdu)
    }

    fn all(decoder: &mut Decoder) -> Vec<Request> {
        std::iter::from_fn(|| decoder.next_request()).collect()
    }

    #[test]
    fn crc_matches_a_known_frame() {
        assert_eq!(rtu(1, &READ[1..6]), READ);
    }

    #[test]
    fn every_split_point_still_decodes_once() {
        let frames = [
            READ.to_vec(),
            // 写多个寄存器：前 8 个字节长得很像 TCP 包头，容易误判
            rtu(1, &[0x10, 0, 0, 0, 2, 4, 1, 2, 3, 4]),
            rtu(1, &[0x0F, 0, 0, 0, 6, 1, 0x2A]),
            encode(Framing::Tcp { transaction: 1 }, 1, &[3, 0, 0, 0, 2]),
            encode(Framing::Tcp { transaction: 0x0103 }, 1, &[0x10, 0, 0, 0, 1, 2, 0, 5]),
        ];
        for frame in frames {
            for cut in 1..frame.len() {
                let mut d = Decoder::default();
                d.push(&frame[..cut]);
                assert_eq!(d.next_request(), None, "{frame:02X?} 在 {cut} 处提前切出");
                d.push(&frame[cut..]);
                let got = all(&mut d);
                assert_eq!(got.len(), 1, "{frame:02X?} 从 {cut} 处断开");
                assert_eq!(encode(got[0].framing, got[0].unit, &got[0].pdu), frame);
                assert!(d.is_empty());
            }
        }
    }

    #[test]
    fn glued_frames_and_leading_garbage() {
        let mut d = Decoder::default();
        d.push(&[0xFF, 0x55, 0xAA]);
        d.push(&READ);
        d.push(&encode(Framing::Tcp { transaction: 7 }, 1, &[4, 0, 1, 0, 1]));
        let got = all(&mut d);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].framing, Framing::Rtu);
        assert_eq!(got[1].framing, Framing::Tcp { transaction: 7 });
    }

    #[test]
    fn unknown_function_is_still_a_request() {
        let mut d = Decoder::default();
        d.push(&rtu(1, &[0x2B, 0x0E, 1, 0]));
        assert_eq!(d.next_request().unwrap().pdu[0], 0x2B);
    }

    #[test]
    fn bad_crc_is_not_answered() {
        // 地址用 1 不用 0：地址 0 的报文中间全是 0，CRC 一错就刚好又像一条 TCP 报文
        let mut bad = rtu(1, &[3, 0, 1, 0, 2]);
        bad[7] ^= 1;
        let mut d = Decoder::default();
        d.push(&bad);
        assert_eq!(d.next_request(), None);
    }
}
