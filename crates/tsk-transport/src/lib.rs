//! The link between a board and tsk on another machine: framed JSON messages over any pair of
//! byte streams (a child's pipes, this process's stdio, a Unix socket, an upgraded HTTPS request),
//! with requests, responses and notifications going both ways at once.
//!
//! Synchronous on purpose: a connection is one reader thread plus one short-lived thread per
//! request it is serving. It opens with a hello from each side, which settles the protocol
//! version and proves which machine answered before any request is served or sent. [`auth`] comes
//! before that on every way to a board, and proves who is at the other end.

mod auth;
mod child;
mod connection;
mod frame;
mod message;
mod ssh;
mod upgrade;

pub use auth::{
    admit, new_token, prove, AuthError, Claim, Door, ExchangeGate, Home, PairingCode, Welcome,
    AUTH_TIMEOUT,
};
pub use child::{connect_command, connect_command_unless, open_command, ConnectFailure, Said};
pub use connection::{
    connect, connect_unless, CallError, ConnectError, Connection, Handler, Peer, RefuseAll,
    Streams, HEARTBEAT, MAX_IN_FLIGHT,
};
pub use frame::{MAX_FRAME, MAX_HELLO};
pub use message::{Hello, ProtocolRange, RpcError, PROTOCOL};
pub use ssh::{
    check_destination, check_remote_tsk, ssh_command, ssh_home_command, DEFAULT_REMOTE_TSK,
};
pub use upgrade::{
    dial, Arrival, DialError, LinkUrl, Listener, Slot, Stopper, Tls, HANDSHAKE_TIMEOUT, MAX_PENDING,
};
