//! The filtering proxy a sandbox reaches the network through, owned by the trusted side of the runtime.
//!
//! Only workspace hooks and language-tool installs reach it, through a Unix socket mounted into their otherwise
//! network-free sandbox. It accepts HTTP `CONNECT` and absolute-URI HTTP requests, resolves the destination name itself,
//! admits only public unicast addresses, and connects to the address it vetted, so a second resolution can never
//! redirect it. It logs nothing.

mod address;
mod body;
mod conn;
mod forward;
mod head;
mod headers;
mod network;
mod proxy;
mod tunnel;

pub use network::{Network, SystemNetwork};
pub use proxy::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_IDLE_TIMEOUT, DEFAULT_MAX_CONNECTIONS, Options, Proxy};
