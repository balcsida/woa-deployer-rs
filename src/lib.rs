//! Native deployment tool for Windows on ARM devices.
//!
//! It runs the device scripts published in the WOA-Project Deployment-Feed:
//! [`script`] parses and interprets them, [`functions`] implements what they
//! call, and [`storage`], [`net`] and [`platform`] are the Win32 side.

#[cfg(not(windows))]
compile_error!("woa-deployer drives Windows deployment tools and only builds for Windows");

pub mod archive;
pub mod cli;
pub mod error;
pub mod feed;
pub mod functions;
pub mod net;
pub mod platform;
pub mod script;
pub mod size;
pub mod storage;
