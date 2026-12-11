//! CLI <-> daemon protocol. Lives in the `pal-ipc` crate so that `pal-settings` speaks the
//! same protocol; re-exported here so the daemon keeps using `crate::ipc::*`.

pub use pal_ipc::*;
