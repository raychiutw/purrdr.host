//! 主機服務協定的型別與常數，主機服務與 client 共用。

#[rustfmt::skip]
#[allow(clippy::large_enum_variant)]
mod protocol;

pub use protocol::*;
