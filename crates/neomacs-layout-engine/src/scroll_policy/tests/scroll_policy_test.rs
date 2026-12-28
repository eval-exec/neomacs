use super::*;
use neovm_core::window::ScrollMargin;

fn margin(lines: i64) -> ScrollMargin {
    ScrollMargin::from_lisp_values(lines, None)
}

/// 16 single-letter lines: line N is the letter at charpos `2*(N-1)`, its
/// newline at `2*(N-1)+1`. Charpos 26 is line 14 ("n").
const LINES16: &[u8] = b"a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm\nn\no\np\n";

/// `text` as the line searches read it: unibyte ASCII, so character and
/// byte positions coincide.
fn byte_at(text: &'static [u8]) -> &'static [u8] {
    text
}

#[test]
fn resolve_follows_gnu_precedence() {
    assert_eq!(ScrollPolicy::resolve(0, 0), ScrollPolicy::Recenter);
    assert_eq!(
        ScrollPolicy::resolve(0, 5),
        ScrollPolicy::Step { lines: 5 },
        "scroll-step applies only when scroll-conservatively is 0"
    );
    assert_eq!(
        ScrollPolicy::resolve(10, 5),
        ScrollPolicy::Conservative { max_lines: 10 },
        "scroll-conservatively wins over scroll-step"
    );
    assert_eq!(
        ScrollPolicy::resolve(SCROLL_CONSERVATIVELY_LIMIT, 0),
        ScrollPolicy::Conservative { max_lines: 100 },
        "SCROLL_LIMIT itself still recenters on a far jump"
    );
    assert_eq!(
        ScrollPolicy::resolve(SCROLL_CONSERVATIVELY_LIMIT + 1, 0),
        ScrollPolicy::Unlimited
    );
}

#[test]
fn conservative_scrolls_by_dy_within_its_limit() {
    let policy = ScrollPolicy::Conservative { max_lines: 10 };

    assert_eq!(
        policy.forward_scroll(1, true, 21, ScrollMargin::default()),
        ForwardScroll::Advance { lines: 1 },
        "stepping one line off the bottom scrolls exactly one line"
    );
    assert_eq!(
        policy.forward_scroll(10, true, 21, ScrollMargin::default()),
        ForwardScroll::Advance { lines: 10 }
    );
}

#[test]
fn conservative_recenters_beyond_its_limit() {
    let policy = ScrollPolicy::Conservative { max_lines: 10 };

    // GNU `dy > scroll_max` -> SCROLLING_FAILED -> `recenter:` with
    // centering_position = window_box_height / 2.
    assert_eq!(
        policy.forward_scroll(11, false, 21, ScrollMargin::default()),
        ForwardScroll::Recenter {
            lines_above_point: 10
        }
    );
}

#[test]
fn default_policy_always_recenters_to_the_middle() {
    // GNU's defaults never enter try_scrolling at all, so even a one-line step
    // off the bottom goes to `recenter:`.
    assert_eq!(
        ScrollPolicy::Recenter.forward_scroll(1, true, 21, ScrollMargin::default()),
        ForwardScroll::Recenter {
            lines_above_point: 10
        }
    );
}

#[test]
fn unlimited_puts_point_on_the_last_row_instead_of_centering() {
    // scroll-conservatively > 100 disables centering (xdisp.c:21150): when even
    // the 100-line search fails, point lands on the last usable row.
    assert_eq!(
        ScrollPolicy::Unlimited.forward_scroll(5, true, 21, ScrollMargin::default()),
        ForwardScroll::Advance { lines: 5 }
    );
    assert_eq!(
        ScrollPolicy::Unlimited.forward_scroll(500, false, 21, ScrollMargin::default()),
        ForwardScroll::Recenter {
            lines_above_point: 20
        }
    );
}

#[test]
fn step_scrolls_a_fixed_amount_not_dy() {
    let policy = ScrollPolicy::Step { lines: 4 };

    assert_eq!(
        policy.forward_scroll(1, true, 21, ScrollMargin::default()),
        ForwardScroll::Advance { lines: 4 },
        "scroll-step scrolls by its own amount, not by the distance to point"
    );
    assert_eq!(
        policy.forward_scroll(5, true, 21, ScrollMargin::default()),
        ForwardScroll::Recenter {
            lines_above_point: 10
        },
        "a jump past scroll-step lines fails and recenters"
    );
}

#[test]
fn scroll_margin_lifts_the_bottom_usable_row() {
    assert_eq!(last_usable_row(21, ScrollMargin::default()), 20);
    assert_eq!(last_usable_row(21, margin(3)), 17);
    // The default `maximum-scroll-margin` of 0.25 caps the request at a
    // quarter of the window (GNU window_scroll_margin, window.c:6207).
    assert_eq!(last_usable_row(21, margin(50)), 15);
    // Raising `maximum-scroll-margin` to 0.5 lets the margin reach the middle;
    // the top and bottom margins still cannot meet ((lines - 1) / 2).
    let half = ScrollMargin::from_lisp_values(50, Some(0.5));
    assert_eq!(last_usable_row(21, half), 10);
    assert_eq!(last_usable_row(40, half), 20);
    assert_eq!(last_usable_row(1, margin(4)), 0);
    assert_eq!(last_usable_row(0, ScrollMargin::default()), 0);
}

#[test]
fn line_start_above_lands_on_a_line_beginning() {
    // Point at charpos 26 (line 14). Two lines above is line 12, which starts
    // at charpos 22 -- NOT charpos 21, the newline that ends line 11. Starting
    // on the newline would render an empty leading row and cost a line of text.
    assert_eq!(line_start_above(26, 2, 0, &byte_at(LINES16)), 22);
    assert_eq!(line_start_above(26, 0, 0, &byte_at(LINES16)), 26);
    assert_eq!(
        line_start_above(26, 99, 0, &byte_at(LINES16)),
        0,
        "clamps to the accessible start"
    );
}

#[test]
fn line_start_above_from_mid_line_uses_the_line_point_is_on() {
    // "hello\nworld\n": point at charpos 8 sits inside "world"; one line above
    // is the start of "hello" (charpos 0), not 8 - 1 lines of characters.
    const TEXT: &[u8] = b"hello\nworld\n";
    assert_eq!(line_start_above(8, 0, 0, &byte_at(TEXT)), 6);
    assert_eq!(line_start_above(8, 1, 0, &byte_at(TEXT)), 0);
}

#[test]
fn line_start_below_advances_whole_lines() {
    // From the buffer start, one line down is line 2 (charpos 2).
    assert_eq!(
        line_start_below(0, 1, LINES16.len() as i64, &byte_at(LINES16)),
        2
    );
    assert_eq!(
        line_start_below(0, 5, LINES16.len() as i64, &byte_at(LINES16)),
        10
    );
    assert_eq!(
        line_start_below(0, 0, LINES16.len() as i64, &byte_at(LINES16)),
        0
    );
    assert_eq!(
        line_start_below(0, 99, LINES16.len() as i64, &byte_at(LINES16)),
        LINES16.len() as i64,
        "clamps to the accessible end"
    );
}

#[test]
fn count_lines_bounded_reports_when_it_gave_up() {
    assert_eq!(count_lines_bounded(0, 8, 10, &byte_at(LINES16)), (4, true));
    let (lines, bounded) = count_lines_bounded(0, LINES16.len() as i64, 3, &byte_at(LINES16));
    assert!(!bounded, "scan stopped at the limit");
    assert_eq!(lines, 4, "reports the limit it tripped, not the true total");
}

#[test]
fn backward_minimal_scroll_puts_point_on_the_top_margin_row() {
    // GNU's backward branch scrolls just enough: point ends on the first row
    // the top `scroll-margin` allows, and the text below it stays put.
    for policy in [
        ScrollPolicy::Conservative { max_lines: 20 },
        ScrollPolicy::Unlimited,
    ] {
        assert_eq!(
            policy.backward_scroll(1, true, 21, ScrollMargin::default()),
            0
        );
        assert_eq!(policy.backward_scroll(1, true, 21, margin(3)), 3);
    }
}

#[test]
fn backward_recenters_when_the_jump_is_too_far() {
    // Conservative gives up past its limit and centres point (xdisp.c:21188)…
    assert_eq!(
        ScrollPolicy::Conservative { max_lines: 10 }.backward_scroll(
            50,
            false,
            21,
            ScrollMargin::default()
        ),
        10
    );
    // …but scroll-conservatively > 100 never centres: point stays at the top
    // margin even when the minimal scroll failed (xdisp.c:21183).
    assert_eq!(
        ScrollPolicy::Unlimited.backward_scroll(500, false, 21, ScrollMargin::default()),
        0
    );
}

#[test]
fn backward_default_policy_centers_point() {
    assert_eq!(
        ScrollPolicy::Recenter.backward_scroll(1, true, 21, ScrollMargin::default()),
        10
    );
}

#[test]
fn backward_step_moves_the_start_by_scroll_step_not_to_point() {
    // GNU scrolls the start back by exactly `scroll-step` lines, so point ends
    // up `step - lines_back` rows below the new start rather than on top of it.
    let policy = ScrollPolicy::Step { lines: 3 };
    assert_eq!(
        policy.backward_scroll(1, true, 21, ScrollMargin::default()),
        2
    );
    assert_eq!(
        policy.backward_scroll(3, true, 21, ScrollMargin::default()),
        0
    );
    // With a non-zero top scroll-margin, `lines_back` is the distance from
    // point to `scroll_margin_pos` (margin rows below old window_start), so
    // scrolling window_start back by `step` puts point at
    // `(step - lines_back + margin).max(margin)` (GNU src/xdisp.c:19615).
    assert_eq!(
        ScrollPolicy::Step { lines: 5 }.backward_scroll(3, true, 21, margin(3)),
        5
    );
    assert_eq!(
        ScrollPolicy::Step { lines: 5 }.backward_scroll(4, true, 21, margin(3)),
        4
    );
    assert_eq!(
        ScrollPolicy::Step { lines: 5 }.backward_scroll(5, true, 21, margin(3)),
        3
    );
}

/// The per-character searches these functions replaced, kept as the reference
/// the `memchr` searches must agree with.
mod per_char {
    pub(super) fn count_lines_bounded(from: i64, to: i64, limit: i64, text: &[u8]) -> (i64, bool) {
        let mut lines = 0;
        for pos in from..to {
            if text.get(pos as usize) == Some(&b'\n') {
                lines += 1;
                if lines > limit {
                    return (lines, false);
                }
            }
        }
        (lines, true)
    }

    pub(super) fn line_start_above(point: i64, lines_above: i64, start: i64, text: &[u8]) -> i64 {
        let is_line_start = |pos: i64| pos <= start || text.get(pos as usize - 1) == Some(&b'\n');
        let mut pos = point.max(start);
        while !is_line_start(pos) {
            pos -= 1;
        }
        let mut moved = 0;
        while moved < lines_above && pos > start {
            pos -= 1;
            while !is_line_start(pos) {
                pos -= 1;
            }
            moved += 1;
        }
        pos
    }

    pub(super) fn line_start_below(from: i64, lines: i64, end: i64, text: &[u8]) -> i64 {
        let mut pos = from;
        let mut moved = 0;
        while moved < lines && pos < end {
            if text.get(pos as usize) == Some(&b'\n') {
                moved += 1;
            }
            pos += 1;
        }
        pos
    }
}

#[test]
fn line_searches_agree_with_the_per_char_walk() {
    // A 9,000-byte line, plus empty lines and a missing final newline.
    let long = "y".repeat(9_000);
    let text = format!("ab\n\n{long}\ncd\n\n\nlast");
    let text = text.as_bytes();
    let len = text.len() as i64;
    let positions: Vec<i64> = [
        0, 1, 2, 3, 4, 5, 4_100, 8_000, 9_003, 9_004, 9_005, 9_007, 9_008,
    ]
    .into_iter()
    .chain([len - 4, len - 1, len])
    .collect();
    for &a in &positions {
        for &b in &positions {
            for n in [-1, 0, 1, 2, 3, 7] {
                assert_eq!(
                    count_lines_bounded(a, b, n, &text),
                    per_char::count_lines_bounded(a, b, n, text),
                    "count_lines_bounded({a}, {b}, {n})"
                );
                assert_eq!(
                    line_start_above(b, n, a, &text),
                    per_char::line_start_above(b, n, a, text),
                    "line_start_above({b}, {n}, {a})"
                );
                assert_eq!(
                    line_start_below(a, n, b, &text),
                    per_char::line_start_below(a, n, b, text),
                    "line_start_below({a}, {n}, {b})"
                );
            }
        }
    }
}

/// A partly visible bottom point row recenters under GNU's defaults and is
/// fitted only under a scrolling policy (xdisp.c try_cursor_movement
/// :20097-20125, redisplay_window :21087-21108). The GUI oracle row
/// cursor_row_walk_matches_gnu_* (line-spacing and tall mode-line cases)
/// observes the same split on GNU 31.1.
#[test]
fn partially_visible_point_row_recenters_unless_a_scrolling_policy_applies() {
    assert_eq!(
        ScrollPolicy::Recenter.partially_visible_point_row(27, margin(0)),
        PartiallyVisiblePointRow::Recenter {
            lines_above_point: 13
        }
    );
    for policy in [
        ScrollPolicy::Conservative { max_lines: 5 },
        ScrollPolicy::Unlimited,
        ScrollPolicy::Step { lines: 2 },
    ] {
        assert_eq!(
            policy.partially_visible_point_row(27, margin(0)),
            PartiallyVisiblePointRow::FitRow,
            "{policy:?}"
        );
    }
}
