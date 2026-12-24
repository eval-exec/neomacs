use std::cfg_select;

cfg_select! {
    target_os = "linux" => {
        mod linux;
        pub(in crate::render_thread) use linux::{
            PlatformMonitorTracker, query_monitor_mm_by_native_id,
        };
        pub(super) use linux::{
            PlatformMonitorMetadata, apply_monitor_workareas, collect_native_monitors,
            monitor_topology_changed, next_platform_deadline, on_about_to_wait_start,
            on_clipboard_initialized, on_resumed, preferred_primary_native_id,
            query_physical_sizes, service_test_controls,
        };
    }
    target_os = "macos" => {
        mod macos;
        pub(in crate::render_thread) use macos::{
            PlatformMonitorTracker, query_monitor_mm_by_native_id,
        };
        pub(super) use macos::{
            PlatformMonitorMetadata, apply_monitor_workareas, collect_native_monitors,
            monitor_topology_changed, next_platform_deadline, on_about_to_wait_start,
            on_clipboard_initialized, on_resumed, preferred_primary_native_id,
            query_physical_sizes, service_test_controls,
        };
    }
    _ => {
        mod unsupported;
        pub(in crate::render_thread) use unsupported::{
            PlatformMonitorTracker, query_monitor_mm_by_native_id,
        };
        pub(super) use unsupported::{
            PlatformMonitorMetadata, apply_monitor_workareas, collect_native_monitors,
            monitor_topology_changed, next_platform_deadline, on_about_to_wait_start,
            on_clipboard_initialized, on_resumed, preferred_primary_native_id,
            query_physical_sizes, service_test_controls,
        };
    }
}
