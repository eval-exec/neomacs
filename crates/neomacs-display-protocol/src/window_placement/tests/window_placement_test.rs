use super::{WindowEdgeOffset, WindowPlacement};

#[test]
fn a_far_offset_counts_from_the_far_edges() {
    let placement = WindowPlacement {
        left: WindowEdgeOffset::Far(-10),
        top: WindowEdgeOffset::Far(-20),
    };
    assert_eq!(placement.fixed(), None);
    assert_eq!(placement.resolve((2560, 1440), (317, 176)), (2233, 1244));
}

#[test]
fn a_near_offset_ignores_the_display_and_the_window() {
    let placement = WindowPlacement::at(-30, 40);
    assert_eq!(placement.fixed(), Some((-30, 40)));
    assert_eq!(placement.resolve((2560, 1440), (317, 176)), (-30, 40));
}

#[test]
fn each_edge_is_independent() {
    let placement = WindowPlacement {
        left: WindowEdgeOffset::Far(0),
        top: WindowEdgeOffset::Near(60),
    };
    assert_eq!(placement.fixed(), None);
    assert_eq!(placement.resolve((2560, 1440), (317, 176)), (2243, 60));
}

#[test]
fn extreme_offsets_saturate() {
    assert_eq!(
        WindowEdgeOffset::Far(i32::MIN).resolve(0, u32::MAX),
        i32::MIN
    );
}

#[test]
fn keep_preserves_current_coordinate_and_merges_with_prior_far_edge() {
    let initial = WindowPlacement {
        left: WindowEdgeOffset::Near(0),
        top: WindowEdgeOffset::Far(-100),
    };
    let partial = WindowPlacement {
        left: WindowEdgeOffset::Near(120),
        top: WindowEdgeOffset::Keep,
    };
    assert_eq!(partial.fixed(), None);
    assert!(!partial.has_far_edge());
    let merged = initial.merge(partial);
    assert_eq!(
        merged,
        WindowPlacement {
            left: WindowEdgeOffset::Near(120),
            top: WindowEdgeOffset::Far(-100),
        }
    );
    assert!(merged.has_far_edge());
    assert_eq!(
        partial.resolve_with_current((50, 620), (2560, 1440), (317, 176)),
        (120, 620)
    );
}
