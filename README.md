# fynd-inblock-builder-protocol

Rust crates for connecting a block builder to the Fynd in-block solver, `fynd-jit-solver`.

Some users send their swaps to Fynd's `FyndJITRouter` contract. When your builder puts such a
swap in a block, the solver can find a better route for it against the state of that block. It
answers with one unsigned transaction, the *frontrun*. The frontrun stores the better route on
the router, so you place it directly before the user's swap. When the swap runs, the router
uses the stored route. If anything doesn't match, the router runs the user's own route
unchanged. In both cases the user's `minAmountOut` applies.

The solver runs as its own process next to your builder. The two talk over a Unix socket or a
TCP connection. This repository holds the client side of that connection and the parts of the
router contract that a builder works with off chain.

```text
┌──────────────────────────────┐   unix:// or tcp://   ┌──────────────────────┐
│ your builder                 │  ── SolveRequest ──▶  │ fynd-jit-solver      │
│  builder-protocol client     │  ◀─ SolveResponse ──  │ (binary from Fynd)   │
│  fynd-jit-router-interface   │  ── Included ──────▶  │                      │
└──────────────────────────────┘                       └──────────────────────┘
```

For each candidate Fynd order, your builder:

1. simulates the user's transaction with the router's observations on, once alone at the top of
   the block and once at its position in your candidate block;
2. sends both simulations to the solver as a `SolveRequest`;
3. gets back a `SolveResponse` that holds a `Frontrun` or nothing;
4. signs the frontrun and places it directly before the user's transaction, if you decide to
   include it;
5. tells the solver when a frontrun lands on chain.

## Contents

- [Crates](#crates)
- [Onboarding](#onboarding)
- [Add the crates to your builder](#add-the-crates-to-your-builder)
- [Run the solver](#run-the-solver)
- [Integration step by step](#integration-step-by-step)
- [Connections](#connections)
- [Wire format](#wire-format)
- [Versions and upgrades](#versions-and-upgrades)
- [Development](#development)
- [License](#license)

## Crates

| crate | what you use it for |
| --- | --- |
| [`builder-protocol`](crates/builder-protocol) | The connection to the solver. `FyndJitSolverClient` connects, does the handshake, sends requests and reads responses. `ListenUrl` parses `unix://` and `tcp://` addresses. It re-exports every type of `builder-types`, so most builders depend on this crate and `fynd-jit-router-interface` only. |
| [`builder-types`](crates/builder-types) | The messages: `SolveRequest`, `ExecutedTx`, `PostState`, `BlockEnv`, `SolveResponse`, `Frontrun`, `RawTx` and `BuilderEvent`. It has few dependencies, for code that only builds or reads messages. |
| [`fynd-jit-router-interface`](crates/fynd-jit-router-interface) | The router, off chain. `observations` turns on the `FyndOrderObserved` log in your simulations and decodes it. `abi` has the router's ABI: `storeBatch` and its revert errors, the `FyndOrderObserved` and `FyndSubstitutionSettled` events, and the views `dictionaryLength`, `ROUTE_CAPACITY`, `BUILDER_ROLE` and `hasRole`. `shift` repairs a frontrun that reverts with `UnexpectedFirstIndex`. `order` computes the router's order key. `route_format` and `bitstream` describe the stored route format. |

The crate docs hold more detail than this README. Run `cargo doc --open` in this repository to
read them.

## Onboarding

1. **Create an EOA for frontruns.** Use a new key, only for this integration. It signs every
   frontrun. Send Fynd the address only. Fynd never needs the key.
2. **Fynd allowlists the EOA.** Fynd grants it `BUILDER_ROLE` on `FyndJITRouter`. Until then,
   every frontrun reverts with `AccessControlUnauthorizedAccount`. To check the grant, call
   `hasRole(BUILDER_ROLE(), eoa)` on the router.
3. **Fund the EOA.** It pays the gas of each frontrun that you include.
4. **Get the solver binary and the router address.** Fynd sends you the `fynd-jit-solver`
   binary and the address of the `FyndJITRouter` proxy on your chain. The proxy address stays
   the same when Fynd upgrades the router.
5. **Integrate**, as described below.

To rotate the key, send Fynd the new address. Fynd grants the role to the new address, then
revokes it from the old one.

## Add the crates to your builder

The crates are not on crates.io. Add them as git dependencies, pinned to a commit of `main`:

```toml
[dependencies]
builder-protocol = { git = "https://github.com/propeller-heads/fynd-inblock-builder-protocol", rev = "<commit>" }
fynd-jit-router-interface = { git = "https://github.com/propeller-heads/fynd-inblock-builder-protocol", rev = "<commit>" }
```

The crates use [alloy](https://github.com/alloy-rs/alloy) 1.x types (`Address`, `B256`, `U256`,
`Bytes`, `Log`, `StateOverride`) and [tokio](https://tokio.rs). Use alloy 1.x in your builder
too, so the types are the same.

Pick a commit whose protocol version matches the solver you run. See
[Versions and upgrades](#versions-and-upgrades).

## Run the solver

### Verify the binary

Fynd sends you the binary for x86_64 Linux directly. Each solver release has a release in this
repository, tagged `fynd-jit-solver-<version>`. That release holds `SHA256SUMS` and its keyless
Sigstore signature, `SHA256SUMS.sigstore.json`. Its notes give the two commands that verify
your copy of the binary, with the exact signing identity. Run both before you deploy a new
version.

### Start it

```bash
fynd-jit-solver \
  --listen unix:///run/fynd-jit.sock \
  --chain <chain> --chain-id <chain id> \
  --fynd-jit-router <router proxy address>
```

- `--listen` is the address that your builder connects to: `unix://<path>` or
  `tcp://<host>:<port>`.
- `--chain` and `--chain-id` name the chain your builder builds for. They default to Base.
  `--chain-id` must equal the chain id that your builder passes to
  `FyndJitSolverClient::connect`. The handshake refuses a connection on a different chain.
- `--fynd-jit-router` must be the router proxy address that your builder uses for its
  simulations.
- `fynd-jit-solver --help` lists every flag. Every flag can also be set through an
  environment variable. Fynd gives you the values of the other required flags.

The solver needs a short time after start to load its market data. Until it is ready, it doesn't
accept connections. When its market data stops updating, it exits with an error. Run it under a
supervisor that restarts it, such as systemd with `Restart=always`. Your builder should
reconnect when the connection drops (see [Connections](#connections)).

### Keep the socket private

The connection has no authentication. Whoever can reach the listen address can send requests,
read the frontruns, and send false inclusion reports. Treat the listen address like the
JSON-RPC port of your builder:

- When the builder and the solver share a machine, use a Unix socket. Restrict the access to
  the socket file with its directory permissions.
- Otherwise, bind to a loopback or private address only.

## Integration step by step

The steps below show the Rust API. Builders that are not written in Rust send the same messages
in the [wire format](#wire-format).

### 1. Simulate the order with observations on

`FyndJITRouter` reports each swap that it executes with a `FyndOrderObserved` log, but only
while its observations are on. They are off on chain, so the blocks you build contain no such
logs. Turn them on with a state override in your own simulations:

```rust
use alloy::rpc::types::state::StateOverride;
use fynd_jit_router_interface::observations::enable_observations;

let mut overrides = StateOverride::default();
enable_observations(&mut overrides, router); // router: the FyndJITRouter proxy address
```

The override writes the word `1` to storage slot 7 of the proxy
(`observations::OBSERVATIONS_ENABLED_SLOT`). If you simulate with your own EVM, write that slot
directly. The override changes nothing else about how the swap executes. It also clears the
router's pause flag in your simulation, which you don't need to handle: Fynd stops the solvers
before it pauses the router.

Simulate the user's transaction twice, with the override, for the block you are building. Use
that block's number, because the order key includes it.

1. **Alone at the top of the block**, on the parent block's state. Keep its logs.
2. **At its position in your candidate block**, after the transactions that you place before it.
   Keep its logs, and the state after the transaction directly before it.

The transaction is a Fynd order if its simulation emits `FyndOrderObserved` from the router
address. This finds swaps that reach the router through another contract, such as an
aggregator or a wallet's contract, as well as direct calls. You don't decode calldata yourself.

```rust
use fynd_jit_router_interface::observations::ObservedOrder;

let Some(order) = ObservedOrder::first_in(&top_of_block_logs, router) else {
    return; // not a Fynd order
};
```

`ObservedOrder::first_in` reads only logs that the router address emitted.

### 2. Build the request

```rust
use builder_protocol::{BlockEnv, ExecutedTx, SolveRequest};

let request = SolveRequest {
    request_id,           // any u64; the response echoes it
    block: BlockEnv {
        block_number,     // the block you are building
        block_timestamp,
        base_fee_per_gas, // must not be zero
    },
    iteration,            // Vec<ExecutedTx>, see below
    top_of_block_logs,    // the logs of simulation 1
};
```

`iteration` is your candidate block up to and including the user's transaction, in execution
order:

- The **last** entry is the user's transaction, with the logs of simulation 2.
- The entry **before** it must have `post_state` set. A `PostState` is the state of every
  account that the block touched so far, after that transaction: balance, nonce, code hash and
  the storage slots it touched. The solver finds the better route on this state. Without it, the
  solver declines the request.
- `post_state` is optional on all other entries. Leave it `None` to keep the request small.
- When the user's transaction is first in the block, `iteration` has that one entry, and the
  logs of the two simulations are the same.

Each `ExecutedTx` holds the transaction's hash, `from`, `to`, `logs`, `gas_used`, `status` and
`post_state`. Pass the logs as your EVM returns them.

### 3. Send it

```rust
use builder_protocol::{FyndJitSolverClient, ListenUrl};

let url: ListenUrl = "unix:///run/fynd-jit.sock".parse()?;
let mut solver = FyndJitSolverClient::connect(&url, chain_id).await?;

match solver.solve(request).await {
    Some(Ok(response)) => {
        if let Some(frontrun) = response.frontrun {
            // step 4
        }
    }
    Some(Err(_)) | None => {
        // the connection failed or the solver hung up: reconnect
    }
}
```

`solve` sends the request and waits for the response with the same `request_id`. The solver
answers each request once. `frontrun: None` means that the solver found nothing to store for
this order at this position. The response doesn't say why.

A frontrun is valid for one block only, so put your own deadline on the wait, for example with
`tokio::time::timeout`. To keep several requests in flight on one connection, call
`send(BuilderEvent::Solve(request))` for each and read the answers with `next_response()`.
Match them to your requests by `request_id`.

You can send a new request for the same order whenever your candidate block changes. Each
request is independent.

### 4. Sign and place the frontrun

```rust
pub struct Frontrun {
    pub order_key: B256,         // the router's key for this order in this block
    pub target_block: u64,       // the only block where the frontrun is valid
    pub tx: RawTx,               // unsigned EIP-1559 transaction to the router
    pub expected_cost_wei: U256, // expected_gas × the base fee in the request
    pub expected_gas: u64,
}
```

`tx` has the destination, value, calldata, gas limit and fee caps. Its priority fee is zero.
Add the nonce of your frontrun EOA and the chain id, sign it with that EOA, and place it:

- **directly before the user's transaction.** The solver found the route on the state after
  the transaction before it. Between the two, put nothing else.
- **in `target_block` only.** In any other block, the frontrun reverts with `WrongBlock`.

Each frontrun stores its route in a slot that other orders can share. If you group several
frontruns before several swaps, a later frontrun can overwrite an earlier one, and the earlier
swap then runs its own route. Placing each frontrun directly before its own swap prevents this.

**Several frontruns in one block.** A frontrun can append entries to the router's on-chain
dictionary. It appends them at the dictionary length that the solver saw. When an earlier
frontrun in the same block appended entries too, the later one reverts with
`UnexpectedFirstIndex(expected, actual)`. To fix it, move its entries to `actual`:

```rust
use alloy::sol_types::SolCall;
use fynd_jit_router_interface::{abi::storeBatchCall, shift::shift_store_batch};

let mut call = storeBatchCall::abi_decode(&frontrun.tx.data)?;
shift_store_batch(&mut call, actual)?; // actual: the dictionary length after the earlier frontruns
frontrun.tx.data = call.abi_encode().into();
```

Take `actual` from the revert data, or call `dictionaryLength()` on the router after the
earlier frontruns. The shifted routes keep their length. `abi::FyndJITRouterErrors`
decodes every revert error of `storeBatch`.

### 5. Decide whether to include it

Your EOA pays the gas of the frontrun. `expected_cost_wei` is the solver's estimate of that
cost at the base fee in the request. On an OP-stack chain, the frontrun also pays an L1 data fee,
which `expected_cost_wei` doesn't include.

When the user's swap runs the stored route, the router can pay a tip to `block.coinbase`, or to
the tip receiver Fynd set for it. The
tip can be smaller than the cost of the frontrun, or zero. Including a frontrun is your
decision. To see what it pays, simulate the frontrun and the user's transaction together with
`block.coinbase` set to your fee recipient. The router then emits `FyndSubstitutionSettled`,
whose `tip` and `tipPaid` fields show the payment. If Fynd set a tip receiver for your fee
recipient, the tip goes to that receiver, and the event's `tipReceiver` field names it. With observations on, the swap's
`FyndOrderObserved` also shows `substituted = true` when the stored route ran.

### 6. Report inclusion

When a block that contains one of your frontruns lands on chain, tell the solver:

```rust
solver.included(frontrun.order_key).await?;
```

The solver uses this to estimate the gas of later frontruns more exactly. Report only frontruns
that landed on chain. There is no response.

## Connections

- **Handshake.** After the connection opens, each side sends a `Hello` with its protocol
  version and chain id, then reads the other side's. If either differs, the connection closes
  and `connect` returns `ConnectError::Handshake`. The error names both values. The solver
  closes a connection that sends no `Hello` within 5 seconds.
- **Several connections.** You can open several connections at the same time, for example one
  for each simulation thread. The solver answers each request on the connection that sent it.
- **Failures.** After an error from `next_response` or `solve`, the connection is not usable.
  Open a new one. When the solver restarts, `connect` fails with `ConnectError::Io` until it
  listens again. Retry with a short delay.

## Wire format

Builders that are not written in Rust implement the protocol directly. Every message, the
`Hello` included, is one frame:

```text
[ body length: u32, big-endian ][ body: postcard encoding of the message ]
```

A body has at most `MAX_FRAME_LEN` bytes (1 MiB). Bodies use
[postcard](https://postcard.jamesmunns.com/wire-format), which encodes integers as varints,
enum variants as a varint index, and byte strings, `Vec`s and maps with a varint length
prefix.

| direction | message | encoding |
| --- | --- | --- |
| both, first | `Hello` | `protocol_version: u32`, `chain_id: u64` |
| builder → solver | `BuilderEvent` | variant `0`: `Solve(SolveRequest)`; variant `1`: `Included { order_key }` |
| solver → builder | solver message | variant `0`: `Solved(SolveResponse)` |

The field order of each message is the order in its Rust definition, in
[`builder-types/src/solve.rs`](crates/builder-types/src/solve.rs) and
[`builder-types/src/lib.rs`](crates/builder-types/src/lib.rs). The alloy types `Address`,
`B256` and `Bytes` encode as length-prefixed byte strings.

[`crates/builder-protocol/tests/fixtures/`](crates/builder-protocol/tests/fixtures) holds the
exact encodings of sample messages, one hex line for each sample. The samples are defined in
[`src/protocol_version.rs`](crates/builder-protocol/src/protocol_version.rs). Test your encoder
and decoder against them.

## Versions and upgrades

Two versions matter:

- **The protocol version**, `ONE_SHOT_PROTOCOL_VERSION` in
  [`crates/builder-protocol/src/solve.rs`](crates/builder-protocol/src/solve.rs). The builder
  and the solver must use the same one. It changes whenever the encoding of a message changes.
  postcard can't detect a field that was added or moved, so there is no compatibility between
  versions, and the handshake enforces an exact match.
- **The crate version**, in [`Cargo.toml`](Cargo.toml). It changes with every release, also
  when the protocol doesn't.

The commit message of each release on `main` says which happened: "Update protocol version to
vN …" or "… without protocol change". When a solver release changes the protocol version,
update the crates in your builder and the solver binary together.

The router is upgradeable behind a proxy whose address doesn't change. A router upgrade can
change the route format. The solver checks the format version that `FyndOrderObserved`
reports, and stops emitting frontruns when it doesn't support it. You then need a new solver
release. Your builder needs no change for this.

## Development

```bash
cargo test
```

The tests include a loopback test of a client and a server over a real socket, and the check
that the wire format matches the recorded fixtures.

This repository is published from Fynd's internal source, one snapshot for each release. Pull
requests to it can't be merged as they are. Report problems in an issue.

## License

[MIT](LICENSE)
