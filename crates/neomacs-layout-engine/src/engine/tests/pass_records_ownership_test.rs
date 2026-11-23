//! Chrome generation is semantic output of one engine's pass. Two engines on
//! the same OS thread must not observe each other's records.

use super::LayoutEngine;

impl LayoutEngine {
    fn probe_note_chrome(&mut self, window_id: i64) {
        self.pass_records.record_chrome_generated(window_id, true);
    }

    fn probe_chrome_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .pass_records
            .chrome_generation()
            .into_iter()
            .map(|(window_id, _)| window_id)
            .collect();
        ids.sort_unstable();
        ids
    }
}

#[test]
fn chrome_generation_belongs_to_the_engine_that_wrote_it() {
    let mut first = LayoutEngine::new_without_font_metrics();
    let mut second = LayoutEngine::new_without_font_metrics();

    first.probe_note_chrome(11);

    assert_eq!(first.probe_chrome_ids(), vec![11]);
    assert!(
        second.probe_chrome_ids().is_empty(),
        "a second engine on this thread observed the first engine's chrome generation"
    );

    second.probe_note_chrome(22);
    assert_eq!(first.probe_chrome_ids(), vec![11]);
    assert_eq!(second.probe_chrome_ids(), vec![22]);

    first.pass_records.reset_chrome_generation();
    assert!(first.probe_chrome_ids().is_empty());
    assert_eq!(
        second.probe_chrome_ids(),
        vec![22],
        "resetting one engine cleared the other engine's chrome generation"
    );
}
