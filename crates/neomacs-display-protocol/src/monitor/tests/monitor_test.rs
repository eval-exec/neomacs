use super::*;

#[test]
fn a_published_relation_replaces_the_one_before() {
    let writer = FrameMonitors::default();
    let reader = writer.clone();
    writer.publish(HashMap::from([
        (1, MonitorId::new(40)),
        (2, MonitorId::new(41)),
    ]));
    assert_eq!(reader.monitor_of(2), Some(MonitorId::new(41)));
    writer.publish(HashMap::from([(1, MonitorId::new(41))]));
    assert_eq!(reader.monitor_of(1), Some(MonitorId::new(41)));
    assert_eq!(reader.monitor_of(2), None);
}
