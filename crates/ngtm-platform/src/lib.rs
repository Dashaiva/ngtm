//! ngtm-platform — everything that calls the operating system, behind neutral functions.
//!
//! Only the Windows implementation exists for now (target is Win10/Win11). Future systems add
//! modules beside `windows` with the same signatures.

#[cfg(windows)]
pub mod windows;

#[cfg(windows)]
pub mod window_picker;
#[cfg(windows)]
pub use window_picker::{
    destroy_highlight, left_button_down, pid_at_cursor, pid_at_screen_point, show_highlight,
    start_pick, window_rect_for_pid, PickEvent, PickHandle,
};

#[cfg(windows)]
pub mod ports;
#[cfg(windows)]
pub use ports::{list_ports, PortRow, Proto};

#[cfg(windows)]
pub mod locks;
#[cfg(windows)]
pub use locks::{close_handle, deep_lockers, file_identity, rm_lockers, scan, Locker, ScanOutcome};

#[cfg(windows)]
pub mod proc_inspect;
#[cfg(windows)]
pub use proc_inspect::{dir_exists, modules, peb_info, ModuleInfo, PebInfo};

#[cfg(windows)]
pub mod threads;
pub mod stacks;
pub mod wsl;
#[cfg(windows)]
pub use threads::{thread_snapshot, wait_chains, ThreadInfo, WaitChain, WaitNode};

#[cfg(windows)]
pub use windows::{
    friendly_name_for_path, sample_net, sample_net_split, sample_system, sample_system_core,
    session_of_pid, snapshot_processes, visible_pids,
};

#[cfg(windows)]
pub mod services;

#[cfg(windows)]
pub mod sampler;
#[cfg(windows)]
pub use sampler::{SampleFrame, Sampler};

#[cfg(windows)]
pub mod startup;

#[cfg(windows)]
pub mod users;

#[cfg(windows)]
pub mod actions;
#[cfg(windows)]
pub use actions::{efficiency_mode, set_efficiency_mode, terminate_process, TerminateOutcome};

#[cfg(windows)]
pub mod suspend;
#[cfg(windows)]
pub use suspend::{resume_process, suspend_block_reason, suspend_process};

#[cfg(windows)]
pub mod topology;
#[cfg(windows)]
pub use topology::{cpu_topology, node_core_counts, physical_core_count, physical_cores_only, smt_sibling_map, CpuSetInfo};

#[cfg(windows)]
pub mod power;
#[cfg(windows)]
pub use power::{active_scheme, parse_guid, set_keep_awake, set_scheme};

#[cfg(windows)]
pub mod restraint;
#[cfg(windows)]
pub use restraint::{foreground_pid, trim_working_set};

#[cfg(windows)]
pub mod rule_actions;
#[cfg(windows)]
pub use rule_actions::{
    priority_class_of, set_affinity, set_io_priority, set_priority_class, set_soft_cpu_sets,
};

#[cfg(windows)]
pub mod launch;
pub mod net_worker;
pub mod disk_worker;
pub mod sensors;
#[cfg(windows)]
pub use launch::{run_elevated_wait, run_new_task, LaunchResult};

#[cfg(windows)]
pub mod app_icons;
#[cfg(windows)]
pub use app_icons::{app_icon_for_path, app_icon_for_pid, encode_bmp32, exe_path_of_pid, AppIcon};

#[cfg(windows)]
pub mod process_details;
#[cfg(windows)]
pub use process_details::{details_of_pid, ProcessDetails};

#[cfg(windows)]
pub mod process_security;
#[cfg(windows)]
pub use process_security::{integrity_label, security_of_pid, ProcessSecurity};

pub mod signature;
pub use signature::{file_key_of, verify_cached, verify_signature, SigCache, SigCacheKey, SigVerdict};

pub mod schtasks;
pub use schtasks::{list_logon_boot_tasks, trigger_label, ScheduledTask};

pub mod privacy;
pub use privacy::privacy_counts;

#[cfg(windows)]
pub mod perf_data;
#[cfg(windows)]
pub use perf_data::PerfData;

#[cfg(windows)]
pub mod shell;
#[cfg(windows)]
pub mod tray_metrics;
#[cfg(windows)]
pub mod mini;
#[cfg(windows)]
pub use shell::{pick_file, post_mini_sample, post_tray_metrics, spawn_shell, MiniBoot, ShellEvent, ShellHandle};

#[cfg(test)]
mod etw_net_probe;

pub mod appearance;
pub use appearance::apps_use_light_mode;
