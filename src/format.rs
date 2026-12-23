//! 数据类型：寄存器只存 16 位，更大的数要几个相邻寄存器拼起来。
//! 类型和字节顺序的规则跟常见的 Modbus 调试软件一致。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Signed16,
    Unsigned16,
    Hex,
    Binary,
    Long,
    ULong,
    Float,
    Double,
}

/// 保存用的编号、界面上的名字、是什么类型
const TABLE: [(&str, &str, Kind); 20] = [
    ("s16", "Signed 有符号", Kind::Signed16),
    ("u16", "Unsigned 无符号", Kind::Unsigned16),
    ("hex", "Hex 十六进制", Kind::Hex),
    ("bin", "Binary 二进制", Kind::Binary),
    ("s32_abcd", "Long AB CD", Kind::Long),
    ("s32_cdab", "Long CD AB", Kind::Long),
    ("s32_badc", "Long BA DC", Kind::Long),
    ("s32_dcba", "Long DC BA", Kind::Long),
    ("u32_abcd", "ULong AB CD", Kind::ULong),
    ("u32_cdab", "ULong CD AB", Kind::ULong),
    ("u32_badc", "ULong BA DC", Kind::ULong),
    ("u32_dcba", "ULong DC BA", Kind::ULong),
    ("f32_abcd", "Float AB CD", Kind::Float),
    ("f32_cdab", "Float CD AB", Kind::Float),
    ("f32_badc", "Float BA DC", Kind::Float),
    ("f32_dcba", "Float DC BA", Kind::Float),
    ("f64_abcd", "Double AB CD EF GH", Kind::Double),
    ("f64_cdab", "Double GH EF CD AB", Kind::Double),
    ("f64_badc", "Double BA DC FE HG", Kind::Double),
    ("f64_dcba", "Double HG FE DC BA", Kind::Double),
];

/// 一种数据类型。里面只是 `TABLE` 的行号，正好也是下拉框的序号
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Format(usize);

impl Default for Format {
    fn default() -> Self {
        Self::UNSIGNED
    }
}

impl TryFrom<String> for Format {
    type Error = String;
    fn try_from(id: String) -> Result<Self, String> {
        TABLE.iter().position(|row| row.0 == id).map(Self).ok_or(format!("没有这种类型：{id}"))
    }
}

impl From<Format> for String {
    fn from(format: Format) -> String {
        TABLE[format.0].0.into()
    }
}

impl Format {
    pub const UNSIGNED: Format = Format(1);

    pub fn all() -> impl Iterator<Item = Format> {
        (0..TABLE.len()).map(Format)
    }

    pub fn from_index(index: usize) -> Option<Self> {
        (index < TABLE.len()).then_some(Self(index))
    }

    pub fn index(self) -> usize {
        self.0
    }

    pub fn name(self) -> &'static str {
        TABLE[self.0].1
    }

    /// 卡片角上的短名字
    pub fn short_name(self) -> String {
        let order = ["ABCD", "CDAB", "BADC", "DCBA"][self.0 % 4];
        match self.kind() {
            Kind::Signed16 => "S16".into(),
            Kind::Unsigned16 => "U16".into(),
            Kind::Hex => "HEX".into(),
            Kind::Binary => "BIN".into(),
            Kind::Long => format!("Long {order}"),
            Kind::ULong => format!("ULong {order}"),
            Kind::Float => format!("Float {order}"),
            Kind::Double => format!("Double {order}"),
        }
    }

    fn kind(self) -> Kind {
        TABLE[self.0].2
    }

    /// 占几个寄存器
    pub fn words(self) -> usize {
        match self.kind() {
            Kind::Double => 4,
            Kind::Long | Kind::ULong | Kind::Float => 2,
            _ => 1,
        }
    }

    /// 在「标准顺序」（AB CD）和本类型的顺序之间转换，来回是同一个操作
    fn reorder(self, words: &mut [u16]) {
        if words.len() > 1 {
            let order = self.0 % 4; // 表里每 4 行一组：ABCD、CDAB、BADC、DCBA
            if order == 1 || order == 3 {
                words.reverse(); // 寄存器倒序
            }
            if order >= 2 {
                words.iter_mut().for_each(|w| *w = w.swap_bytes()); // 每个寄存器内高低字节互换
            }
        }
    }

    /// 拼成一个整数，高位在前
    fn bits(self, words: &[u16]) -> u64 {
        let mut words = words.to_vec();
        self.reorder(&mut words);
        words.iter().fold(0, |bits, &word| bits << 16 | u64::from(word))
    }

    /// 上面的反操作
    fn split(self, bits: u64) -> Vec<u16> {
        let count = self.words();
        let mut words: Vec<u16> = (0..count).rev().map(|i| (bits >> (16 * i)) as u16).collect();
        self.reorder(&mut words);
        words
    }

    /// 寄存器 → 数字，给「自动变化」计算用
    pub fn to_number(self, words: &[u16]) -> f64 {
        let bits = self.bits(words);
        match self.kind() {
            Kind::Signed16 => f64::from(bits as u16 as i16),
            Kind::Long => f64::from(bits as u32 as i32),
            Kind::Float => f64::from(f32::from_bits(bits as u32)),
            Kind::Double => f64::from_bits(bits),
            _ => bits as f64,
        }
    }

    /// 数字 → 寄存器，超出范围的取最接近的值
    pub fn from_number(self, number: f64) -> Vec<u16> {
        // Rust 的 as 从浮点转整数时，超范围会自动取边界值
        self.split(match self.kind() {
            Kind::Signed16 => number as i16 as u16 as u64,
            Kind::Long => number as i32 as u32 as u64,
            Kind::ULong => number as u32 as u64,
            Kind::Float => (number as f32).to_bits().into(),
            Kind::Double => number.to_bits(),
            _ => number as u16 as u64,
        })
    }

    /// 加 1；整数到顶后绕回去
    pub fn step(self, words: &[u16]) -> Vec<u16> {
        match self.kind() {
            Kind::Float | Kind::Double => self.from_number(self.to_number(words) + 1.0),
            _ => self.split(self.bits(words).wrapping_add(1)),
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self.kind(), Kind::Float | Kind::Double)
    }

    /// 寄存器 → 文字
    pub fn show(self, words: &[u16]) -> String {
        let bits = self.bits(words);
        match self.kind() {
            Kind::Hex => format!("0x{bits:04X}"),
            Kind::Binary => {
                let b = format!("{bits:016b}");
                format!("{} {} {} {}", &b[..4], &b[4..8], &b[8..12], &b[12..])
            }
            // {:?} 会写成能原样读回的最短形式，太大太小时自动用 1e20 这种写法
            Kind::Float => trim_zero(format!("{:?}", f32::from_bits(bits as u32))),
            Kind::Double => trim_zero(format!("{:?}", f64::from_bits(bits))),
            _ => self.to_number(words).to_string(),
        }
    }

    /// 文字 → 寄存器。0x 开头一律按十六进制
    pub fn parse(self, text: &str) -> Result<Vec<u16>, String> {
        let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
        let max = if self.words() == 1 { 0xFFFF } else { 0xFFFF_FFFF };
        let bits = match (self.kind(), hex) {
            (Kind::Float, None) => {
                text.parse::<f32>().ok().filter(|f| f.is_finite()).map(|f| f.to_bits().into())
            }
            (Kind::Double, None) => {
                text.parse::<f64>().ok().filter(|f| f.is_finite()).map(f64::to_bits)
            }
            (Kind::Float | Kind::Double, Some(_)) => None,
            (_, Some(digits)) => parse_bits(digits, 16, max),
            (Kind::Hex, None) => parse_bits(&text, 16, max),
            (Kind::Binary, None) => parse_bits(&text, 2, max),
            (kind, None) => {
                // 16 位两种写法都收：-1 就是 65535
                let range = match kind {
                    Kind::Long => i64::from(i32::MIN)..=i64::from(i32::MAX),
                    Kind::ULong => 0..=i64::from(u32::MAX),
                    _ => -0x8000..=0xFFFF,
                };
                let number = text.parse::<i64>().ok().filter(|n| range.contains(n));
                number.map(|n| n as u64 & max)
            }
        };
        bits.map(|bits| self.split(bits)).ok_or_else(|| {
            match self.kind() {
                Kind::Hex => "要填 0000~FFFF 的十六进制数",
                Kind::Binary => "要填最多 16 位的 0 和 1",
                Kind::Long => "要填 -2147483648~2147483647 的整数",
                Kind::ULong => "要填 0~4294967295 的整数",
                Kind::Float | Kind::Double => "要填十进制数，例如 12.5 或 1e-3",
                _ => "要填 -32768~65535 的整数，十六进制请以 0x 开头",
            }
            .into()
        })
    }
}

fn parse_bits(digits: &str, radix: u32, max: u64) -> Option<u64> {
    u64::from_str_radix(digits, radix).ok().filter(|&bits| bits <= max)
}

/// 5.0 显示成 5
fn trim_zero(text: String) -> String {
    text.strip_suffix(".0").map(str::to_string).unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(id: &str) -> Format {
        id.to_string().try_into().unwrap()
    }

    /// 标准答案是用另一份独立的实现（JavaScript 的 DataView）算出来的
    #[test]
    fn same_bytes_as_an_independent_encoder() {
        let cases: [(&str, &str, &[u16]); 16] = [
            ("s32_abcd", "-123456", &[0xFFFE, 0x1DC0]),
            ("s32_cdab", "-123456", &[0x1DC0, 0xFFFE]),
            ("s32_badc", "-123456", &[0xFEFF, 0xC01D]),
            ("s32_dcba", "-123456", &[0xC01D, 0xFEFF]),
            ("u32_abcd", "305419896", &[0x1234, 0x5678]),
            ("u32_cdab", "305419896", &[0x5678, 0x1234]),
            ("u32_badc", "305419896", &[0x3412, 0x7856]),
            ("u32_dcba", "305419896", &[0x7856, 0x3412]),
            ("f32_abcd", "12.5", &[0x4148, 0x0000]),
            ("f32_cdab", "12.5", &[0x0000, 0x4148]),
            ("f32_badc", "12.5", &[0x4841, 0x0000]),
            ("f32_dcba", "12.5", &[0x0000, 0x4841]),
            ("f64_abcd", "-3.14159", &[0xC009, 0x21F9, 0xF01B, 0x866E]),
            ("f64_cdab", "-3.14159", &[0x866E, 0xF01B, 0x21F9, 0xC009]),
            ("f64_badc", "-3.14159", &[0x09C0, 0xF921, 0x1BF0, 0x6E86]),
            ("f64_dcba", "-3.14159", &[0x6E86, 0x1BF0, 0xF921, 0x09C0]),
        ];
        for (id, text, words) in cases {
            let f = format(id);
            assert_eq!(f.parse(text).unwrap(), words, "{id}");
            assert_eq!(f.show(words), text, "{id}");
            assert_eq!(f.from_number(f.to_number(words)), words, "{id}");
        }
    }

    #[test]
    fn everything_shown_can_be_typed_back() {
        for f in Format::all() {
            for text in ["0", "1", "101"] {
                let words = f.parse(text).unwrap();
                assert_eq!(words.len(), f.words());
                assert_eq!(f.parse(&f.show(&words)).unwrap(), words, "{} {text}", f.name());
            }
        }
        assert_eq!(format("s16").show(&[0xFFFF]), "-1");
        assert_eq!(format("bin").show(&[5]), "0000 0000 0000 0101");
        assert_eq!(format("f32_abcd").show(&format("f32_abcd").parse("1e20").unwrap()), "1e20");
    }

    #[test]
    fn input_rules() {
        assert_eq!(format("u16").parse(" -1 ").unwrap(), [0xFFFF]);
        assert_eq!(format("u16").parse("0x1f4").unwrap(), [500]);
        assert_eq!(format("hex").parse("1F4").unwrap(), [500]);
        assert_eq!(format("s32_abcd").parse("0xFFFFFFFF").unwrap(), [0xFFFF, 0xFFFF]);
        for (id, bad) in [
            ("u16", ""), ("u16", "abc"), ("u16", "65536"), ("u16", "-32769"), ("u16", "1.5"),
            ("hex", "10000"), ("bin", "2"), ("s32_abcd", "2147483648"), ("u32_abcd", "-1"),
            ("f32_abcd", "1e39"), ("f32_abcd", "0x41480000"), ("f64_abcd", "x"),
        ] {
            assert!(format(id).parse(bad).is_err(), "{id} {bad}");
        }
    }

    #[test]
    fn step_wraps() {
        assert_eq!(format("u16").step(&[0xFFFF]), [0]);
        assert_eq!(format("u32_cdab").step(&[0xFFFF, 0]), [0, 1]);
        let f = format("f32_abcd");
        assert_eq!(f.show(&f.step(&f.parse("1.5").unwrap())), "2.5");
    }
}
