//! Keys, pins, pairing tokens and rustls configurations for remote hosts over
//! TLS (D57).
//!
//! A server's daemon and each client install keep one ECDSA P-256 key
//! ([`KeyPair`], PKCS#8 in a mode `0600` file). Peers present raw public keys
//! (RFC 7250) instead of certificates and are named by a [`Pin`], the SHA-256
//! of their SubjectPublicKeyInfo. A [`PairToken`] carries the server's pin and
//! a one-time secret from `jidr server pair` to `jidr remote add`.
//!
//! [`server_config`] accepts any client key that proves it holds its private
//! key (the daemon decides what a key may do), and [`client_config`] accepts
//! only the pinned server key. Both are TLS 1.3 only, ALPN [`ALPN`], with the
//! aws-lc-rs provider and no session resumption.
//!
//! Nothing here logs, prints or puts in an error a private key or a pairing
//! secret.

mod config;
mod keepalive;
mod keys;
mod token;

pub use config::{ALPN, client_config, is_pin_mismatch, peer_pin, server_config};
pub use keepalive::{PENDING, PendingLimit, keep_alive};
pub use keys::{KeyPair, Pin, create_private_dir};
pub use token::{PairToken, secret_matches};
