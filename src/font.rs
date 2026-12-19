//! 3x5 font covering what the daemons draw: digits, D, H, M and space.
//! Narrow so a countdown fits in one 4-column half of the display.

/// Glyph width and height in pixels.
pub const WIDTH: usize = 3;
pub const HEIGHT: usize = 5;

/// Pixels of `c`, row by row, 1 = lit. Anything outside the font is blank.
#[rustfmt::skip]
pub fn glyph(c: char) -> [u8; WIDTH * HEIGHT] {
    match c {
        '0' => [1, 1, 1,  1, 0, 1,  1, 0, 1,  1, 0, 1,  1, 1, 1],
        '1' => [0, 0, 1,  0, 0, 1,  0, 0, 1,  0, 0, 1,  0, 0, 1],
        '2' => [1, 1, 1,  0, 0, 1,  1, 1, 1,  1, 0, 0,  1, 1, 1],
        '3' => [1, 1, 1,  0, 0, 1,  1, 1, 1,  0, 0, 1,  1, 1, 1],
        '4' => [1, 0, 1,  1, 0, 1,  1, 1, 1,  0, 0, 1,  0, 0, 1],
        '5' => [1, 1, 1,  1, 0, 0,  1, 1, 1,  0, 0, 1,  1, 1, 1],
        '6' => [1, 1, 1,  1, 0, 0,  1, 1, 1,  1, 0, 1,  1, 1, 1],
        '7' => [1, 1, 1,  0, 0, 1,  0, 0, 1,  0, 0, 1,  0, 0, 1],
        '8' => [1, 1, 1,  1, 0, 1,  1, 1, 1,  1, 0, 1,  1, 1, 1],
        '9' => [1, 1, 1,  1, 0, 1,  1, 1, 1,  0, 0, 1,  1, 1, 1],
        'D' => [1, 1, 0,  1, 0, 1,  1, 0, 1,  1, 0, 1,  1, 1, 0],
        'H' => [1, 0, 1,  1, 0, 1,  1, 1, 1,  1, 0, 1,  1, 0, 1],
        'M' => [1, 0, 1,  1, 1, 1,  1, 0, 1,  1, 0, 1,  1, 0, 1],
        _ => [0; WIDTH * HEIGHT],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_characters_have_distinct_glyphs() {
        let chars: Vec<char> = "0123456789DHM".chars().collect();
        for (i, &a) in chars.iter().enumerate() {
            assert_ne!(glyph(a), glyph(' '), "{a} has no glyph");
            for &b in &chars[i + 1..] {
                assert_ne!(glyph(a), glyph(b), "{a} and {b} look the same");
            }
        }
        assert_eq!(glyph('?'), glyph(' '), "unknown characters are blank");
    }
}
