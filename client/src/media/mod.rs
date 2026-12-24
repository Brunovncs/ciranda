//! Sound, cameras, screens and the WebRTC connections that carry them.

pub mod audio;
pub mod background;
pub mod call;
pub mod camera;
pub mod composite;
pub mod deepfilter;
pub mod diagnose;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod loopback;
pub mod music;
pub mod pace;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod replay;
pub mod rtc;
pub mod screen;
pub mod share;
pub mod soften;
pub mod video;
pub mod voice;
pub mod worker;
pub mod yuv;
