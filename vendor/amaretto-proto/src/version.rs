/// Amaretto package version, as reported to clients and providers.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Wire protocol version sent in `hello` and `init` frames.
pub const PROTOCOL_VERSION: u64 = 1;
