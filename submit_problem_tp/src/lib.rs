use cfg_if::cfg_if;

pub mod handler;
pub mod payload;

cfg_if! {
    if #[cfg(target_arch = "wasm32")] {
        #[macro_use]
        extern crate sabre_sdk;
    } else {
        #[macro_use(info, error, trace)]
        extern crate log;
    }
}

