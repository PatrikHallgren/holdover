//! Local pairing and sync.
//!
//! No account, relay, or cloud. A one-time code in a QR payload authenticates
//! the first connection. After that, both sides require the peer's pinned
//! key inside TLS 1.3. Nothing is written until both sides have the same
//! preview and the initiating person has resolved every conflict.

mod discover;
mod identity;
mod session;
mod tls;

pub use discover::{
    advertise, browse, host_kind, host_rank, is_tailscale, is_tailscale_ipv6, local_hosts,
    sort_hosts, tailscale_hosts, tailscale_ipv6_only, Advertisement, Found, DEFAULT_PORT,
    SERVICE_TYPE,
};
pub use identity::{
    decode_qr_image, identity_from_parts, new_identity, offer_qr, offer_qr_png, parse_offer,
    pin_from_hex, unix_now, Identity, Offer,
};
pub use session::{
    join_pair, join_pair_with, join_pair_with_stop, open_sync, open_sync_many,
    open_sync_many_with_stop, preview_value, AcceptedSync, Catalog, ClientSync, Library,
    ListenerDoor, PairWait, Peer, Pending, StreamAbort, SyncListener, PREVIEW_WAIT, SYNC_HANDSHAKE,
};
pub use tls::LanError;

/// How long a pairing code stays valid.
pub const PAIR_TTL_SECS: u64 = 600;
