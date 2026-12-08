//! Apple silicon's coprocessors (D543): the mailbox each one is reached through and RTKit, the
//! protocol their firmware speaks. The display coprocessor (DCP), the system management
//! controller and the NVMe controller's ANS all build on these.

pub mod dart;
pub mod dcp;
pub mod epic;
pub mod mailbox;
pub mod properties;
pub mod rtkit;

/// The devices the `apple-display` driver module takes (#221): Apple's display coprocessors,
/// the built-in screen's and the external ports' (`dcpext`).
pub const DISPLAY_MODULE_MATCHES: &[crate::module::index::ModuleMatch<'static>] = &[
    crate::module::index::ModuleMatch::Compatible(b"apple,dcp"),
    crate::module::index::ModuleMatch::Compatible(b"apple,dcpext"),
];
