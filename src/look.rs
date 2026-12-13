//! The colours as shown: whatever the user picks, text and accent stay readable.

const WHITE: &str = "#ffffff";
const BLACK: &str = "#000000";

fn rgb(c: &str) -> [u8; 3] {
    [1, 3, 5].map(|i| u8::from_str_radix(c.get(i..i + 2).unwrap_or("0"), 16).unwrap_or(0))
}

/// Relative luminance, 0 to 1 (WCAG).
pub fn light(c: &str) -> f64 {
    let [r, g, b] = rgb(c).map(|v| {
        let v = v as f64 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

pub fn contrast(a: &str, b: &str) -> f64 {
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The one of white and black that reads better on `c`.
fn ink(c: &str) -> &'static str {
    if contrast(c, WHITE) >= contrast(c, BLACK) { WHITE } else { BLACK }
}

fn mix(a: &str, b: &str, t: f64) -> String {
    let (a, b) = (rgb(a), rgb(b));
    let part = |i: usize| (a[i] as f64 + (b[i] as f64 - a[i] as f64) * t).round() as u8;
    format!("#{:02x}{:02x}{:02x}", part(0), part(1), part(2))
}

/// `c` moved toward white or black just far enough to stand out from `on`.
pub fn visible(c: &str, on: &str, least: f64) -> String {
    (0..=10).map(|n| mix(c, ink(on), n as f64 / 10.0)).find(|c| contrast(c, on) >= least).unwrap_or_else(|| ink(on).into())
}

/// Background, bar and text of the user's own theme, made readable: one text colour serves both surfaces, so a
/// bar on the other side of light and dark is drawn toward the background.
pub fn readable(bg: &str, bar: &str, text: &str) -> (String, String, String) {
    let side = ink(bg);
    let bar = (0..=10).map(|n| mix(bar, bg, n as f64 / 10.0)).find(|c| ink(c) == side).unwrap_or_else(|| bg.into());
    let clear = contrast(text, bg) >= 4.5 && contrast(text, &bar) >= 4.5;
    let text = if clear { text } else { side };
    (bg.into(), bar, text.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_the_user_picks_disappears() {
        let steps = ["00", "40", "80", "c0", "ff"];
        let all: Vec<String> = (0..125).map(|n| format!("#{}{}{}", steps[n / 25], steps[n / 5 % 5], steps[n % 5])).collect();
        for bg in &all {
            for bar in all.iter().step_by(7) {
                for text in all.iter().step_by(11) {
                    let (bg, bar, text) = readable(bg, bar, text);
                    assert!(contrast(&text, &bg) >= 4.5 && contrast(&text, &bar) >= 4.5, "{bg} {bar} {text}");
                }
                assert!(contrast(&visible(bar, bg, 2.5), bg) >= 2.5);
            }
        }
        // A readable choice is left exactly as picked.
        assert_eq!(readable("#120b1f", "#1d1330", "#f3edff"), ("#120b1f".into(), "#1d1330".into(), "#f3edff".into()));
    }
}
