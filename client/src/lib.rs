pub mod agc;
pub mod audio;
pub mod config;
pub mod props;
pub mod mp3;
pub mod proto;
pub mod record;
pub mod screen;
pub mod secret;
mod srv;
pub mod talk;
pub mod voice;
mod horizon;

// The launcher calls the crate-root `hooks()` that `#[mod_api::sunrise_mod]` emits.
pub use horizon::hooks;
