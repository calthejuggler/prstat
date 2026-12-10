//! Colours for the board: a near-black background with plain grey text, like
//! a default terminal, and a colour per column. Every colour is an exact RGB
//! value rather than one of the terminal's 16 named colours, because themes
//! remap those freely and contrast can't be guaranteed. The board paints its
//! own background so each foreground/background pair below has a known
//! contrast ratio.

use crate::classify::Column;
use ratatui::style::Color;

/// Board background.
pub const BASE_BG: Color = Color::Rgb(0x0c, 0x0c, 0x0c);
/// Background of the selected card.
pub const SELECTED_BG: Color = Color::Rgb(0x26, 0x26, 0x26);
/// Titles and other main text.
pub const TEXT_FG: Color = Color::Rgb(0xe4, 0xe4, 0xe4);
/// Reasons, ages and the draft badge.
pub const MUTED_FG: Color = Color::Rgb(0xb2, 0xb2, 0xb2);
/// The key hint line.
pub const HINT_FG: Color = Color::Rgb(0x9e, 0x9e, 0x9e);
/// Dark text on a coloured background (selected header, question badge).
pub const INVERSE_FG: Color = Color::Rgb(0x0c, 0x0c, 0x0c);
pub const ERROR_FG: Color = Color::Rgb(0xf3, 0x8b, 0xa8);
pub const STALE_FG: Color = Color::Rgb(0xcb, 0xa6, 0xf7);
pub const QUESTION_BG: Color = Color::Rgb(0xf9, 0xe2, 0xaf);

/// Each column's colour, used for its header and its cards' borders.
pub fn column_color(column: Column) -> Color {
    match column {
        Column::SelfReview => Color::Rgb(0xcb, 0xa6, 0xf7),
        Column::WaitingForBot => Color::Rgb(0x89, 0xdc, 0xeb),
        Column::FixComments => Color::Rgb(0xfa, 0xb3, 0x87),
        Column::Lfr => Color::Rgb(0xf9, 0xe2, 0xaf),
        Column::ReadyToMerge => Color::Rgb(0xa6, 0xe3, 0xa1),
    }
}

fn channel(c: u8) -> f64 {
    let c = f64::from(c) / 255.0;
    if c <= 0.039_28 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(c: Color) -> f64 {
    let Color::Rgb(r, g, b) = c else {
        panic!("theme colours must be RGB, got {c:?}");
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// WCAG 2 contrast ratio between two RGB colours, from 1 to 21.
pub fn contrast(a: Color, b: Color) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::Column;

    /// WCAG AA for normal text.
    const TEXT: f64 = 4.5;
    /// WCAG AA for borders and other non-text UI.
    const UI: f64 = 3.0;

    #[test]
    fn body_text_is_readable() {
        for fg in [TEXT_FG, MUTED_FG, ERROR_FG, STALE_FG] {
            for bg in [BASE_BG, SELECTED_BG] {
                assert!(
                    contrast(fg, bg) >= TEXT,
                    "{fg:?} on {bg:?}: {:.2}",
                    contrast(fg, bg)
                );
            }
        }
    }

    #[test]
    fn column_headers_are_readable_both_ways() {
        for c in Column::ALL {
            let col = column_color(c);
            assert!(
                contrast(col, BASE_BG) >= TEXT,
                "{c:?} header on base: {:.2}",
                contrast(col, BASE_BG)
            );
            assert!(
                contrast(INVERSE_FG, col) >= TEXT,
                "{c:?} selected header: {:.2}",
                contrast(INVERSE_FG, col)
            );
        }
    }

    #[test]
    fn borders_and_badges_meet_ui_contrast() {
        for c in Column::ALL {
            for bg in [BASE_BG, SELECTED_BG] {
                assert!(
                    contrast(column_color(c), bg) >= UI,
                    "{c:?} border on {bg:?}"
                );
            }
        }
        assert!(contrast(INVERSE_FG, QUESTION_BG) >= TEXT);
        assert!(contrast(HINT_FG, BASE_BG) >= TEXT);
    }

    #[test]
    fn columns_have_distinct_colours() {
        let mut seen: Vec<Color> = Column::ALL.iter().map(|c| column_color(*c)).collect();
        seen.dedup();
        assert_eq!(seen.len(), 5);
    }

    #[test]
    fn contrast_matches_wcag_reference_values() {
        let black = Color::Rgb(0, 0, 0);
        let white = Color::Rgb(255, 255, 255);
        assert!((contrast(black, white) - 21.0).abs() < 0.01);
        assert!((contrast(white, white) - 1.0).abs() < 0.01);
        // #777777 on white is the classic 4.48:1 just-fails-AA example.
        assert!((contrast(Color::Rgb(0x77, 0x77, 0x77), white) - 4.48).abs() < 0.01);
    }
}
