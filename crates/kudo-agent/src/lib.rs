//! Shared agent-session primitives used by puppets, shims, and nodes.
//!
//! implements: 6ef3ee5372f765ed412ba7157e49b7b2c2dc758814cbbd51ee0beeaa000ebcb6@6ef3ee5372f765ed412ba7157e49b7b2c2dc758814cbbd51ee0beeaa000ebcb6
//! task: 1e71785baf52b8d311d302b3239b2fa6bad73c7436e71802b5c1e7b675934b6e@3b598f8547b4c1cbd3c5895094a23612949fed5825b35b79cce72ca8a8dc8a80

pub mod env;
pub mod puppet_progress;
pub mod puppet_ready;
pub mod session;

pub use env::SessionSetup;
pub use session::{SessionMailbox, render_messages, session_info};

use std::io::Read as _;

/// A fresh random UUID (v4), also accepted by agent CLIs as a session id.
pub fn new_lease_id() -> std::io::Result<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}
