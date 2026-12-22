//! Jidr core model: devices, profiles, images, root state, jobs, error codes,
//! protocol types and the `CommandProvider` trait.

pub mod cancel;
pub mod display;
pub mod error;
pub mod model;
pub mod names;
pub mod paths;
pub mod physical;
pub mod process;
pub mod provider;
pub mod rpc;
pub mod shot;
pub mod simulator;
pub mod stream;
pub mod sync;
pub mod track;
#[cfg(feature = "watch")]
pub mod watch;

pub use cancel::Cancel;
pub use display::display_path;
pub use error::{ErrorCode, JidrError, JidrResult, ResultExt};
pub use model::*;
pub use names::check_host_name;
pub use paths::{Endpoint, JidrPaths};
pub use physical::{
    PhoneBattery, PhoneConnectInfo, PhoneConnection, PhoneScreen, PhoneState, PhysicalDevice,
};
pub use simulator::{
    SimConnectInfo, SimDeviceTypeInfo, SimHolder, SimLease, SimRuntimeInfo, SimState, Simulator,
};
