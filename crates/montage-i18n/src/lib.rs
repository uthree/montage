//! Compiled UI localization tables for Montage.

mod text {
    include!(concat!(env!("OUT_DIR"), "/atelier_i18n.rs"));
}

pub use text::{Key, Language, messages, t};
