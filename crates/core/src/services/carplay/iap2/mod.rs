//! iAP2, the accessory protocol CarPlay starts with, over USB or Bluetooth.
//!
//! - `link`: packets, their checksums and the link's synchronization;
//! - `control`: the control session's messages and parameters;
//! - `delivery`: the link's detect marker, SYN exchange, and numbered,
//!   acknowledged and retransmitted packets, without I/O;
//! - `control`: the control session's messages and parameters;
//! - `authentication`: proving the accessory to the iPhone with the MFi
//!   coprocessor;
//! - `identification`: who the accessory is, and its transports;
//! - `accessory`: the control session as wireless CarPlay runs it, up to the
//!   hotspot's network for the iPhone.
//!
//! Still to write: CarPlayStartSession, once the session over Wi-Fi exists.

pub mod accessory;
pub mod authentication;
pub mod control;
pub mod delivery;
pub mod identification;
pub mod link;

/// The sessions the accessory offers in its SYN.
pub const CONTROL_SESSION: u8 = 10;
pub const EXTERNAL_ACCESSORY_SESSION: u8 = 11;
pub const FILE_TRANSFER_SESSION: u8 = 12;
