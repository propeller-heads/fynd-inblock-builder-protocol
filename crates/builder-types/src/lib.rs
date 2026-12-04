use std::collections::HashMap;

use alloy::primitives::{Address, Bytes, Log, B256, U256};
use serde::{Deserialize, Serialize};

mod solve;

pub use solve::{BuilderEvent, Frontrun, SolveRequest, SolveResponse};

/// Block-level environment for a building iteration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockEnv {
    pub block_number: u64,
    pub block_timestamp: u64,
    pub base_fee_per_gas: u64,
}

/// A transaction executed within a builder iteration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutedTx {
    pub tx_hash: B256,
    pub from: Address,
    pub to: Option<Address>,
    pub logs: Vec<Log>,
    pub gas_used: u64,
    pub status: bool,
    /// State after this transaction, cumulative over the iteration so far.
    ///
    /// Having `PostState` at each transaction allows the solver to find an optimal position for
    /// the improved transaction. This functionality is not implemented yet. `PostState` after
    /// the one-before-last transaction (i.e. before the transaction containing the to-be-resolved
    /// order) is required.
    pub post_state: Option<PostState>,
}

/// Post-execution account state snapshot for a builder iteration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PostState {
    pub accounts: HashMap<Address, AccountState>,
}

/// Snapshot of a single account after execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountState {
    pub balance: U256,
    pub nonce: u64,
    pub code_hash: B256,
    pub storage: HashMap<U256, U256>,
}

/// An unsigned EIP-1559 transaction payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawTx {
    pub to: Option<Address>,
    pub value: U256,
    pub data: Bytes,
    pub gas_limit: u64,
    pub max_fee_per_gas: u128,
    pub max_priority_fee_per_gas: u128,
}

/// Which `FyndJITRouter` entrypoint a swap was sent to.
///
/// The variant fixes how the `swaps` blob is laid out and, on a route-store miss, which
/// entrypoint the original route is forwarded to. Together with whether the swap is funded
/// through Permit2, it identifies one of the six entrypoints exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwapKind {
    Single,
    Sequential,
    Split { n_tokens: U256 },
}

/// Client-fee parameters as they appeared on the original router call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientFee {
    /// `uint32` since `TychoRouterV3` widened it — the value fits well inside `u16`, but the
    /// ABI does not, and the entrypoint selectors move with it.
    pub bps: u32,
    pub receiver: Address,
    pub max_contribution: U256,
    pub deadline: U256,
    pub signature: Bytes,
}
