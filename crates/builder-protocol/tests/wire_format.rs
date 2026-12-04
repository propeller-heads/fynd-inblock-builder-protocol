//! What actually goes on the wire.
//!
//! Postcard is not self-describing: a value decodes against whatever the reader's types say,
//! with no field names or tags to disagree with. Every check here exists because the failure
//! it prevents is silent — a misparse into plausible numbers rather than an error.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "unwrapping is idiomatic in tests"
)]

use std::collections::HashMap;

use alloy::primitives::{address, Address, Bytes, Log, LogData, B256, U256};
use builder_protocol::{
    AccountState, BlockEnv, BuilderEvent, ExecutedTx, Frontrun, MessageCodec, PostState, RawTx,
    SolveRequest, SolveResponse, MAX_FRAME_LEN,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio_util::bytes::BytesMut;
use tokio_util::codec::{Decoder, Encoder};

const SENDER: Address = address!("1111111111111111111111111111111111111111");
const TOKEN_IN: Address = address!("2222222222222222222222222222222222222222");
const TOKEN_OUT: Address = address!("3333333333333333333333333333333333333333");
const TX_HASH: B256 = B256::repeat_byte(0x0A);
const ORDER_KEY: B256 = B256::repeat_byte(0x0C);

/// Encodes and decodes through the real codec, so the length prefix is exercised too.
///
/// The payload types do not derive `PartialEq`, so the round trip is asserted on the debug
/// rendering — which names every field, and is exactly what a shifted-by-one misparse would
/// change.
fn round_trip<T>(value: T) -> T
where
    T: Serialize + DeserializeOwned,
{
    let mut codec = MessageCodec::<T, T>::new();
    let mut buffer = BytesMut::new();
    codec.encode(value, &mut buffer).unwrap();
    codec.decode(&mut buffer).unwrap().expect("a whole frame")
}

fn assert_round_trips<T>(value: T)
where
    T: Serialize + DeserializeOwned + std::fmt::Debug,
{
    let before = format!("{value:?}");

    assert_eq!(format!("{:?}", round_trip(value)), before);
}

fn solve_request() -> SolveRequest {
    SolveRequest {
        request_id: 7,
        block: BlockEnv {
            block_number: 49_959_633,
            block_timestamp: 1_770_000_000,
            base_fee_per_gas: 5_000_000,
        },
        iteration: vec![executed_tx(), executed_tx()],
        top_of_block_logs: executed_tx().logs,
    }
}

fn frontrun() -> Frontrun {
    Frontrun {
        order_key: ORDER_KEY,
        target_block: 49_959_633,
        tx: RawTx {
            to: Some(TOKEN_IN),
            value: U256::ZERO,
            data: Bytes::from_static(&[0x01, 0x02, 0x03]),
            gas_limit: 680_000,
            max_fee_per_gas: 6_000_000,
            max_priority_fee_per_gas: 1_000_000,
        },
        expected_cost_wei: U256::from(158_088_000_000u64),
        expected_gas: 26_348,
    }
}

/// One executed transaction with a log, since `alloy::Log` is the one payload field whose
/// serde impl has a human-readable form that postcard must not take.
fn executed_tx() -> ExecutedTx {
    ExecutedTx {
        tx_hash: TX_HASH,
        from: SENDER,
        to: Some(TOKEN_OUT),
        logs: vec![Log {
            address: TOKEN_IN,
            data: LogData::new_unchecked(
                vec![B256::repeat_byte(0x11)],
                Bytes::from_static(&[0x22, 0x33]),
            ),
        }],
        gas_used: 119_724,
        status: true,
        post_state: Some(post_state()),
    }
}

fn post_state() -> PostState {
    let mut storage = HashMap::new();
    storage.insert(U256::from(1u64), U256::from(2u64));
    let mut accounts = HashMap::new();
    accounts.insert(
        SENDER,
        AccountState {
            balance: U256::from(3u64),
            nonce: 4,
            code_hash: B256::repeat_byte(0x55),
            storage,
        },
    );
    PostState { accounts }
}

#[test]
fn every_builder_event_round_trips() {
    assert_round_trips(BuilderEvent::Solve(solve_request()));
    assert_round_trips(BuilderEvent::Included {
        order_key: ORDER_KEY,
    });
}

#[test]
fn every_solve_response_round_trips() {
    assert_round_trips(SolveResponse {
        request_id: 7,
        frontrun: Some(frontrun()),
    });
    assert_round_trips(SolveResponse {
        request_id: 8,
        frontrun: None,
    });
}

/// `alloy::Log` serializes flattened for JSON and unflattened for a binary format. Postcard
/// has to get the second one, and a value that took the first would be unreadable rather
/// than wrong — so this pins the property directly rather than trusting the round trip above
/// to have exercised it.
#[test]
fn logs_survive_the_binary_form_of_their_serde_impl() {
    let tx = round_trip(executed_tx());

    assert_eq!(tx.logs.len(), 1);
    assert_eq!(tx.logs[0].address, TOKEN_IN);
    assert_eq!(tx.logs[0].topics(), [B256::repeat_byte(0x11)]);
    assert_eq!(tx.logs[0].data.data, Bytes::from_static(&[0x22, 0x33]));
}

#[test]
fn a_length_above_the_limit_is_refused_without_allocating_for_it() {
    let claimed = MAX_FRAME_LEN + 1;
    let mut buffer = BytesMut::from(&u32::try_from(claimed).unwrap().to_be_bytes()[..]);
    let capacity_before = buffer.capacity();

    let error = MessageCodec::<BuilderEvent, BuilderEvent>::new()
        .decode(&mut buffer)
        .unwrap_err();

    assert!(
        format!("{error}").contains(&claimed.to_string()),
        "the error should name the claimed length: {error}"
    );
    assert_eq!(buffer.capacity(), capacity_before);
}

#[test]
fn a_frame_at_the_limit_is_accepted() {
    let mut codec = MessageCodec::<BuilderEvent, BuilderEvent>::new();
    let mut buffer = BytesMut::new();
    // A request whose log data lands the body just under the cap once postcard's length
    // prefixes are on it: the guard is on the frame, not on the payload.
    let data = Bytes::from(vec![0x11u8; MAX_FRAME_LEN - 512]);
    let mut request = solve_request();
    request.iteration.clear();
    request.top_of_block_logs = vec![Log {
        address: TOKEN_IN,
        data: LogData::new_unchecked(vec![], data.clone()),
    }];
    codec
        .encode(BuilderEvent::Solve(request), &mut buffer)
        .unwrap();

    let decoded = codec.decode(&mut buffer).unwrap().expect("a whole frame");

    assert!(
        matches!(decoded, BuilderEvent::Solve(request) if request.top_of_block_logs[0].data.data == data),
        "a frame just under the cap should survive"
    );
}

#[test]
fn a_partial_frame_yields_nothing_and_completes_later() {
    let mut codec = MessageCodec::<BuilderEvent, BuilderEvent>::new();
    let mut whole = BytesMut::new();
    codec
        .encode(
            BuilderEvent::Included {
                order_key: ORDER_KEY,
            },
            &mut whole,
        )
        .unwrap();

    let mut buffer = whole.split_to(whole.len() - 1);
    assert!(codec.decode(&mut buffer).unwrap().is_none());

    buffer.extend_from_slice(&whole);
    assert!(codec.decode(&mut buffer).unwrap().is_some());
}

#[test]
fn frames_in_one_buffer_decode_in_order() {
    let mut codec = MessageCodec::<BuilderEvent, BuilderEvent>::new();
    let mut buffer = BytesMut::new();
    for byte in [0xAAu8, 0xBB] {
        codec
            .encode(
                BuilderEvent::Included {
                    order_key: B256::repeat_byte(byte),
                },
                &mut buffer,
            )
            .unwrap();
    }

    let mut seen = Vec::new();
    while let Some(BuilderEvent::Included { order_key }) = codec.decode(&mut buffer).unwrap() {
        seen.push(order_key[0]);
    }

    assert_eq!(seen, [0xAA, 0xBB]);
    assert!(buffer.is_empty());
}

/// Postcard cannot deserialize `#[serde(flatten)]` or an untagged enum — both need
/// `deserialize_any`, which a non-self-describing format does not have. Adding either to a
/// payload type would break the wire at run time rather than at compile time, so the source
/// is checked directly: a type that no message here happens to carry would slip past a
/// round-trip test.
#[test]
fn no_builder_types_payload_carries_flatten_or_an_untagged_enum() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../builder-types/src");
    for file in ["lib.rs", "solve.rs"] {
        let source =
            std::fs::read_to_string(dir.join(file)).expect("builder-types sits beside this crate");

        for forbidden in ["flatten", "untagged"] {
            let offender = source
                .lines()
                .find(|line| line.contains("serde(") && line.contains(forbidden));

            assert!(
                offender.is_none(),
                "builder-types/src/{file} uses serde({forbidden}), which postcard cannot carry: \
                 {offender:?}"
            );
        }
    }
}
