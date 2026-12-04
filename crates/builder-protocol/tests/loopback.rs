//! The protocol over a real socket: a builder connects, sends solve requests, and takes the
//! responses back.
//!
//! Everything here drives [`serve_one_shot`] over a Unix socket in the system temp directory.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "unwrapping is idiomatic in tests"
)]

use std::path::PathBuf;
use std::time::Duration;

use alloy::primitives::{address, Address, Bytes, B256, U256};
use builder_protocol::{
    serve_one_shot, BlockEnv, BuilderEvent, ConnectError, Frontrun, FyndJitSolverClient,
    HandshakeError, Hello, ListenUrl, Listener, MessageCodec, RawTx, SolveRequest, SolveResponse,
    ONE_SHOT_PROTOCOL_VERSION,
};
use futures::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_util::codec::Framed;

const CHAIN_ID: u64 = 8453;
const TOKEN_IN: Address = address!("4200000000000000000000000000000000000006");

/// How long a test waits for something that should be immediate.
const SOON: Duration = Duration::from_secs(5);

/// A socket path short enough for `sun_path`, unique per test.
fn socket_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("fynd-jit-{name}-{}.sock", std::process::id()))
}

fn frontrun(target_block: u64) -> Frontrun {
    Frontrun {
        order_key: ORDER_KEY,
        target_block,
        tx: RawTx {
            to: Some(TOKEN_IN),
            value: U256::ZERO,
            data: Bytes::from_static(&[0x01]),
            gas_limit: 100_000,
            max_fee_per_gas: 6_000_000,
            max_priority_fee_per_gas: 1_000_000,
        },
        expected_cost_wei: U256::from(1u64),
        expected_gas: 26_348,
    }
}

/// A solver serving on a fresh socket, with the request channel the solve loop would own.
struct Solver {
    url: ListenUrl,
    _requests: mpsc::Receiver<builder_protocol::OneShotRequest>,
    served: tokio::task::JoinHandle<()>,
}

impl Solver {
    async fn start(name: &str) -> Self {
        let listener = Listener::bind(&ListenUrl::Unix(socket_path(name)))
            .await
            .unwrap();
        let url = listener.local_url().unwrap();
        let (sender, requests) = mpsc::channel(16);
        let served = tokio::spawn(serve_one_shot(listener, CHAIN_ID, sender));
        Self {
            url,
            _requests: requests,
            served,
        }
    }
}

impl Drop for Solver {
    fn drop(&mut self) {
        self.served.abort();
    }
}

async fn soon<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(SOON, future)
        .await
        .expect("this should not have taken five seconds")
}

/// Postcard has no forward compatibility, so a version mismatch is a hard stop rather than a
/// negotiation.
#[tokio::test]
async fn a_mismatched_protocol_version_closes_the_connection() {
    let solver = Solver::start("version").await;
    let stream = builder_protocol::connect(&solver.url).await.unwrap();
    let mut hellos = Framed::new(stream, MessageCodec::<Hello, Hello>::new());

    hellos
        .send(Hello {
            protocol_version: ONE_SHOT_PROTOCOL_VERSION + 1,
            chain_id: CHAIN_ID,
        })
        .await
        .unwrap();

    // The solver's own hello arrives — it sends before it reads — and then the socket ends.
    assert!(soon(hellos.next()).await.is_some());
    assert!(soon(hellos.next()).await.is_none());
}

#[tokio::test]
async fn a_mismatched_chain_id_closes_the_connection() {
    let solver = Solver::start("chain").await;

    let error = FyndJitSolverClient::connect(&solver.url, CHAIN_ID + 1)
        .await
        .expect_err("a builder on another chain must not be served");

    assert!(
        format!("{error}").contains(&(CHAIN_ID + 1).to_string()),
        "the error should name both chains: {error}"
    );
}

/// The builder learns both versions, so its operator knows which side is out of date.
#[tokio::test]
async fn a_solver_on_another_protocol_version_is_refused_with_both_versions() {
    let listener = Listener::bind(&ListenUrl::Unix(socket_path("client-version")))
        .await
        .unwrap();
    let url = listener.local_url().unwrap();
    let solver = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut hellos = Framed::new(stream, MessageCodec::<Hello, Hello>::new());
        hellos
            .send(Hello {
                protocol_version: ONE_SHOT_PROTOCOL_VERSION + 1,
                chain_id: CHAIN_ID,
            })
            .await
            .unwrap();
        hellos
    });

    let error = soon(FyndJitSolverClient::connect(&url, CHAIN_ID))
        .await
        .map(drop)
        .expect_err("a solver on another protocol version must be refused");

    assert!(
        matches!(
            error,
            ConnectError::Handshake(HandshakeError::ProtocolVersion {
                ours: ONE_SHOT_PROTOCOL_VERSION,
                theirs,
            }) if theirs == ONE_SHOT_PROTOCOL_VERSION + 1
        ),
        "{error}"
    );
    drop(soon(solver).await.unwrap());
}

/// The solver handshakes each connection in its own task, under a five-second timeout. A peer
/// that never sends its hello must not hold up the builders that connect after it.
#[tokio::test]
async fn a_silent_peer_does_not_delay_the_next_connection() {
    let solver = Solver::start("silent").await;
    let _silent = builder_protocol::connect(&solver.url).await.unwrap();

    tokio::time::timeout(
        Duration::from_secs(1),
        FyndJitSolverClient::connect(&solver.url, CHAIN_ID),
    )
    .await
    .expect("the silent peer delayed the next handshake")
    .unwrap();
}

/// The router's key for the order the solve tests use.
const ORDER_KEY: B256 = B256::repeat_byte(0x0C);

/// Empty solve request.
fn solve_request(request_id: u64, block: u64) -> SolveRequest {
    SolveRequest {
        request_id,
        block: BlockEnv {
            block_number: block,
            block_timestamp: 200,
            base_fee_per_gas: 300,
        },
        iteration: vec![],
        top_of_block_logs: vec![],
    }
}

#[tokio::test]
async fn colliding_request_ids_reply_only_on_their_own_socket() {
    let listener = Listener::bind(&ListenUrl::Unix(socket_path("requests")))
        .await
        .unwrap();
    let url = listener.local_url().unwrap();
    let (sender, mut requests) = mpsc::channel(16);
    let served = tokio::spawn(serve_one_shot(listener, CHAIN_ID, sender));
    let mut clients = Vec::new();
    for block in [100, 101] {
        let mut client = soon(FyndJitSolverClient::connect(&url, CHAIN_ID))
            .await
            .unwrap();
        client
            .send(BuilderEvent::Solve(solve_request(7, block)))
            .await
            .unwrap();
        clients.push(client);
    }
    let mut pending = [
        soon(requests.recv()).await.unwrap(),
        soon(requests.recv()).await.unwrap(),
    ];
    pending.reverse();
    for (event, reply) in pending {
        let BuilderEvent::Solve(request) = event else {
            unreachable!()
        };
        let target_block = request.block.block_number;
        reply
            .try_send(SolveResponse {
                request_id: request.request_id,
                frontrun: (target_block == 100).then(|| frontrun(target_block)),
            })
            .unwrap();
    }
    let first = soon(clients[0].next_response()).await.unwrap().unwrap();
    let second = soon(clients[1].next_response()).await.unwrap().unwrap();
    assert_eq!(first.request_id, 7);
    assert_eq!(first.frontrun.unwrap().order_key, ORDER_KEY);
    assert_eq!(second.request_id, 7);
    assert!(second.frontrun.is_none());
    clients[0].included(ORDER_KEY).await.unwrap();
    let (event, _) = soon(requests.recv()).await.unwrap();
    assert!(matches!(event, BuilderEvent::Included { order_key } if order_key == ORDER_KEY));
    drop(requests);
    soon(served).await.unwrap();
    for client in &mut clients {
        assert!(matches!(
            soon(client.next_response()).await,
            None | Some(Err(_))
        ));
    }
}

/// A response to an earlier request nobody waits for any more is not taken as the answer.
#[tokio::test]
async fn a_solve_waits_for_the_response_carrying_its_own_request_id() {
    let listener = Listener::bind(&ListenUrl::Unix(socket_path("solve")))
        .await
        .unwrap();
    let url = listener.local_url().unwrap();
    let (sender, mut requests) = mpsc::channel(16);
    let _served = tokio::spawn(serve_one_shot(listener, CHAIN_ID, sender));
    let mut client = FyndJitSolverClient::connect(&url, CHAIN_ID).await.unwrap();

    let solver = tokio::spawn(async move {
        let (event, reply) = soon(requests.recv()).await.unwrap();
        let BuilderEvent::Solve(request) = event else {
            unreachable!()
        };
        for request_id in [request.request_id - 1, request.request_id] {
            reply
                .send(SolveResponse {
                    request_id,
                    frontrun: None,
                })
                .await
                .unwrap();
        }
        requests
    });
    let response = soon(client.solve(solve_request(8, 100)))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(response.request_id, 8);
    drop(soon(solver).await.unwrap());
}
