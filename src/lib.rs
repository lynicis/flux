/// Upper bound on concurrent network requests (metadata and archives).
pub(crate) const MAX_CONCURRENT_REQUESTS: usize = 16;

pub mod cache;
pub mod commands;
mod dart_test;
mod flutter_test;
#[doc(hidden)]
pub use flutter_test::{CaseName, flutter_option_takes_value};
pub mod lockfile;
pub mod package_config;
pub mod provider;
pub mod pubdev;
pub mod pubspec;
pub mod resolver;
pub mod scripts;
pub mod sdk;
pub mod version;
pub mod warm;
