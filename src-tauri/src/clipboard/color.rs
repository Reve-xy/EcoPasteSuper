//! 颜色格式解析与互转：HEX / RGB(A) / HSL(A) / CMYK → 三格式输出。
//!
//! 供右键菜单「粘贴颜色为 HEX / RGB / CMYK」使用；`cmyk()` 不是合法 CSS，
//! 色块预览也经此转换为 `rgb()` 串。

use crate::core::{AppError, Result};

/// 解析后的 RGB 值（0-255）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    pub fn to_rgb_string(self) -> String {
        format!("rgb({}, {}, {})", self.r, self.g, self.b)
    }

    /// RGB → CMYK（0-100 百分比，K 优先的经典公式）。
    pub fn to_cmyk_string(self) -> String {
        let r = f64::from(self.r) / 255.0;
        let g = f64::from(self.g) / 255.0;
        let b = f64::from(self.b) / 255.0;

        let k = 1.0 - r.max(g).max(b);
        if (1.0 - k).abs() < f64::EPSILON {
            return "cmyk(0%, 0%, 0%, 100%)".to_owned();
        }

        let c = ((1.0 - r - k) / (1.0 - k) * 100.0).round();
        let m = ((1.0 - g - k) / (1.0 - k) * 100.0).round();
        let y = ((1.0 - b - k) / (1.0 - k) * 100.0).round();
        let k = (k * 100.0).round();

        format!("cmyk({c}%, {m}%, {y}%, {k}%)")
    }

    /// 按目标格式输出。
    pub fn format(self, target: ColorFormat) -> String {
        match target {
            ColorFormat::Hex => self.to_hex(),
            ColorFormat::Rgb => self.to_rgb_string(),
            ColorFormat::Cmyk => self.to_cmyk_string(),
        }
    }
}

/// 颜色粘贴目标格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorFormat {
    Hex,
    Rgb,
    Cmyk,
}

impl ColorFormat {
    /// 前端传入的格式标识（serde 之前的手动解析，避免小端 enum 序列化歧义）。
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "hex" => Ok(Self::Hex),
            "rgb" => Ok(Self::Rgb),
            "cmyk" => Ok(Self::Cmyk),
            _ => Err(AppError::Clipboard(format!(
                "unknown color format: {value}"
            ))),
        }
    }
}

/// 把任意支持的颜色串解析为 RGB。不认识的颜色串返回错误（调用方兜底原样写回）。
pub fn parse_color(text: &str) -> Result<Rgb> {
    let value = text.trim();

    if let Some(rgb) = parse_hex(value) {
        return Ok(rgb);
    }
    if let Some(rgb) = parse_rgb_fn(value) {
        return Ok(rgb);
    }
    if let Some(rgb) = parse_hsl_fn(value) {
        return Ok(rgb);
    }
    if let Some(rgb) = parse_cmyk_fn(value) {
        return Ok(rgb);
    }

    Err(AppError::Clipboard(format!("not a color: {value}")))
}

fn parse_hex(value: &str) -> Option<Rgb> {
    let hex = value.strip_prefix('#')?;
    let bytes = hex.as_bytes();
    match hex.len() {
        3 | 4 => {
            let r = expand_hex_digit(*bytes.first()?)?;
            let g = expand_hex_digit(*bytes.get(1)?)?;
            let b = expand_hex_digit(*bytes.get(2)?)?;
            Some(Rgb { r, g, b })
        }
        6 | 8 => {
            let r = u8::from_str_radix(hex.get(0..2)?, 16).ok()?;
            let g = u8::from_str_radix(hex.get(2..4)?, 16).ok()?;
            let b = u8::from_str_radix(hex.get(4..6)?, 16).ok()?;
            Some(Rgb { r, g, b })
        }
        _ => None,
    }
}

fn expand_hex_digit(byte: u8) -> Option<u8> {
    let text = std::str::from_utf8(std::slice::from_ref(&byte)).ok()?;
    let value = u8::from_str_radix(text, 16).ok()?;
    Some(value * 16 + value)
}

/// `rgb(12, 34, 56)` / `rgba(12, 34, 56, 0.5)`；分量允许百分比。
fn parse_rgb_fn(value: &str) -> Option<Rgb> {
    let parts = fn_parts(value, "rgb")?;
    let r = channel_to_u8(parts.first()?.trim())?;
    let g = channel_to_u8(parts.get(1)?.trim())?;
    let b = channel_to_u8(parts.get(2)?.trim())?;
    Some(Rgb { r, g, b })
}

/// `hsl(210, 50%, 40%)` / `hsla(...)`；h 0-360（允许 deg）。
fn parse_hsl_fn(value: &str) -> Option<Rgb> {
    let parts = fn_parts(value, "hsl")?;
    let h_raw = parts.first()?.trim().trim_end_matches("deg");
    let h: f64 = h_raw.parse().ok()?;
    let s = percent(parts.get(1)?)?;
    let l = percent(parts.get(2)?)?;

    Some(hsl_to_rgb(h, s, l))
}

/// `cmyk(0%, 100%, 100%, 0%)`；分量 0-100（百分号可省）。
pub fn parse_cmyk_fn(value: &str) -> Option<Rgb> {
    let parts = fn_parts(value, "cmyk")?;
    let c = percent(parts.first()?)?;
    let m = percent(parts.get(1)?)?;
    let y = percent(parts.get(2)?)?;
    let k = percent(parts.get(3)?)?;

    let to =
        |v: f64| -> u8 { ((1.0 - v.min(100.0) / 100.0) * (1.0 - k / 100.0) * 255.0).round() as u8 };

    Some(Rgb {
        r: to(c),
        g: to(m),
        b: to(y),
    })
}

/// 取 `name(a, b, c...)` 的逗号分量；name 匹配前缀并允许 alpha 后缀（rgba/hsla）。
fn fn_parts<'a>(value: &'a str, name: &str) -> Option<Vec<&'a str>> {
    let lower = value.to_ascii_lowercase();
    let head_len = lower
        .strip_prefix(name)
        .map(|rest| value.len() - rest.len())
        .or_else(|| {
            lower
                .strip_prefix(&format!("{name}a"))
                .map(|rest| value.len() - rest.len())
        })?;

    let open = value[head_len..].find('(')? + head_len;
    let close = value.rfind(')')?;
    if close <= open {
        return None;
    }

    Some(value[open + 1..close].split(',').collect())
}

fn percent(part: &str) -> Option<f64> {
    let text = part.trim().trim_end_matches('%');
    let value: f64 = text.parse().ok()?;
    Some(value.clamp(0.0, 100.0))
}

fn channel_to_u8(part: &str) -> Option<u8> {
    if part.ends_with('%') {
        let value: f64 = part.trim_end_matches('%').parse().ok()?;
        return Some((value.clamp(0.0, 100.0) / 100.0 * 255.0).round() as u8);
    }
    let value: f64 = part.parse().ok()?;
    Some(value.clamp(0.0, 255.0).round() as u8)
}

/// HSL → RGB（CSS 规范算法，s/l 为 0-1）。
fn hsl_to_rgb(h: f64, s: f64, l: f64) -> Rgb {
    let h = ((h % 360.0) + 360.0) % 360.0 / 360.0;
    let s = s / 100.0;
    let l = l / 100.0;

    if s == 0.0 {
        let v = (l * 255.0).round() as u8;
        return Rgb { r: v, g: v, b: v };
    }

    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;

    let convert = |mut t: f64| -> u8 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }

        let value = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };

        (value * 255.0).round() as u8
    };

    Rgb {
        r: convert(h + 1.0 / 3.0),
        g: convert(h),
        b: convert(h - 1.0 / 3.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_variants() {
        assert_eq!(
            parse_color("#FF5733").unwrap(),
            Rgb {
                r: 255,
                g: 87,
                b: 51
            }
        );
        assert_eq!(
            parse_color("#f53").unwrap(),
            Rgb {
                r: 255,
                g: 85,
                b: 51
            }
        );
        assert_eq!(
            parse_color("#FF5733CC").unwrap(),
            Rgb {
                r: 255,
                g: 87,
                b: 51
            }
        );
    }

    #[test]
    fn parses_rgb_and_percent() {
        assert_eq!(
            parse_color("rgb(255, 87, 51)").unwrap(),
            Rgb {
                r: 255,
                g: 87,
                b: 51
            }
        );
        assert_eq!(
            parse_color("rgba(100%, 34.1%, 20%, 0.5)").unwrap(),
            Rgb {
                r: 255,
                g: 87,
                b: 51
            }
        );
    }

    #[test]
    fn parses_hsl() {
        let rgb = parse_color("hsl(12, 100%, 60%)").unwrap();
        assert_eq!(
            rgb,
            Rgb {
                r: 255,
                g: 92,
                b: 51
            }
        );
    }

    #[test]
    fn parses_cmyk() {
        let rgb = parse_color("cmyk(0%, 66%, 80%, 0%)").unwrap();
        assert_eq!(
            rgb,
            Rgb {
                r: 255,
                g: 87,
                b: 51
            }
        );
    }

    #[test]
    fn formats_round_trip() {
        let rgb = Rgb {
            r: 255,
            g: 87,
            b: 51,
        };
        assert_eq!(rgb.to_hex(), "#FF5733");
        assert_eq!(rgb.to_rgb_string(), "rgb(255, 87, 51)");
        assert!(rgb.to_cmyk_string().starts_with("cmyk(0%, 66%, 80%, 0%)"));
    }

    #[test]
    fn rejects_non_color() {
        assert!(parse_color("hello world").is_err());
        assert!(parse_color("rgb(1, 2)").is_err());
    }
}
