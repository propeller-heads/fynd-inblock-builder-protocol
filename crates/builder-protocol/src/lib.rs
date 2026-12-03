//! The wire protocol between a block builder and the fynd JIT route solver.
//!
//! Running the solver in-process requires the builder to be a Rust program that links the
//! solver as a library. This crate lets a builder in a separate
//! process talk to the solver over a socket, on the same machine or the same local network.
//! The solver can then ship as an artefact a builder simply runs.
//!
//! # Shape
//!
//! The solver runs [`serve_one_shot`]. The builder dials it with
//! [`FyndJitSolverClient::connect`].
//!
//! The builder sends one [`BuilderEvent::Solve`] per order and gets one [`SolveResponse`]
//! back. The response carries the request's id and a [`Frontrun`], or `None` when the solver
//! declines. [`BuilderEvent::Included`] tells the solver that a frontrun landed. It gets no
//! response.
//!
//! A builder may open several connections. Each response goes back on the connection that
//! sent the request.
//!
//! Each side sends a [`Hello`] first and reads the peer's before anything else. Both hellos
//! must carry [`ONE_SHOT_PROTOCOL_VERSION`] and the same chain id, or the connection closes.
//! Frames are a 4-byte big-endian length prefix followed by a postcard body, capped at
//! [`MAX_FRAME_LEN`].
//!
//! Bump [`ONE_SHOT_PROTOCOL_VERSION`] on any change to how a one-shot message encodes. The
//! `protocol_version` unit test enforces it: it compares fixed samples of each message
//! against encodings recorded in `tests/fixtures/`, together with the version they were
//! recorded at. When the encoding changes, bump the version and re-record with
//! `UPDATE_FIXTURES=1 cargo test -p builder-protocol --lib protocol_version`.
//!
//! Postcard rather than bincode because its wire format is specified rather than
//! implementation-defined, and its varint integers are smaller. It is serde-native, so the
//! derives already on [`builder_types`] carry over untouched. The cost, taken knowingly, is
//! that a non-Rust builder reimplements the encoding by hand. Postcard also cannot carry
//! `#[serde(flatten)]` or an untagged enum, since both need `deserialize_any`. Nothing in
//! `builder_types` uses either. `tests/wire_format.rs` checks `builder-types/src/lib.rs` and
//! `builder-types/src/solve.rs` for both.
//!
//! # The router reports the order, not the builder
//!
//! The builder does not decode orders. It simulates the order's transaction with
//! `FyndJITRouter`'s observations enabled: once alone at the top of the block, and once at the
//! end of a candidate iteration. Each run emits a `FyndOrderObserved` log. The
//! [`SolveRequest`] carries both, and the solver reads the order from them.
//!
//! This matters for wrapped calls. Most flow is expected to reach `FyndJITRouter` from an
//! integrator's own contract. The order key the router computes binds `msg.sender`, which on
//! a wrapped call is that contract, not the EOA that signed the transaction. The log carries
//! the order key and sender as the router saw them, so neither side has to reconstruct them.
//!
//! # The network is assumed to be trusted
//!
//! There is no authentication, and none is planned. The two processes are the same
//! operator's. They share a machine over a Unix socket, or a private network over TCP. The
//! [`ListenUrl`] the solver is given is the whole of the access control, exactly as it is for
//! the JSON-RPC endpoint the same builder already runs.
//!
//! The solver accepts every connection that completes the handshake. On a `tcp://` listener
//! reachable from outside, anyone who can dial it can send fabricated requests and read the
//! frontruns that come back. They can also send fabricated [`BuilderEvent::Included`]
//! events, which skew the solver's gas estimates. Bind to a Unix socket where the two
//! processes share a machine. Bind to a loopback or otherwise private address where they do
//! not.
//!
//! # Everything payload-shaped is re-exported
//!
//! A builder depends on this crate alone and gets [`SolveRequest`], [`Frontrun`] and the rest
//! with it, which is what lets `builder-types` stay dependency-light.

#![warn(missing_docs)]

mod codec;
mod handshake;
#[cfg(test)]
mod protocol_version;
mod solve;
mod transport;

pub use builder_types::{
    AccountState, BlockEnv, BuilderEvent, ClientFee, ExecutedTx, Frontrun, PostState, RawTx,
    SolveRequest, SolveResponse, SwapKind,
};
pub use codec::{CodecError, MessageCodec, MAX_FRAME_LEN};
pub use handshake::{HandshakeError, Hello};
pub use solve::{
    serve as serve_one_shot, ConnectError, FyndJitSolverClient, Request as OneShotRequest,
    ONE_SHOT_PROTOCOL_VERSION,
};
pub use transport::{connect, DuplexStream, ListenUrl, ListenUrlError, Listener};
