//! 帶憑證或內容的線格式型別,除錯格式不得印出內容。

use purrdr_relay_wire::frame::{Frame, FrameDecoder};
use purrdr_relay_wire::pairing_code::{Commitment, Nonce, verification_code};
use purrdr_relay_wire::pairing_wire::{PairingRequest, PairingReveal, PairingStatus};

const SECRET: &str = "s3cret-value";

fn assert_hidden(value: &dyn std::fmt::Debug, shown: &str) {
    for text in [format!("{value:?}"), format!("{value:#?}")] {
        assert!(!text.contains(SECRET), "{text}");
        assert!(text.contains(shown), "看不出是哪一種:{text}");
    }
}

fn request() -> PairingRequest {
    PairingRequest {
        pairing_code: SECRET.to_owned(),
        device_name: "Laptop".to_owned(),
        device_approval: true,
        commitment: None,
    }
}

fn approved() -> PairingStatus {
    PairingStatus::ApprovedWithToken {
        device_token: SECRET.to_owned(),
        app_key: Some(SECRET.to_owned()),
    }
}

fn pending() -> PairingStatus {
    PairingStatus::Pending {
        verification_code: SECRET.to_owned(),
        expires_at: "2026-12-07T10:10:00Z".to_owned(),
        approval_id: None,
    }
}

#[test]
fn pairing_messages_hide_the_pairing_code_the_token_the_app_key_and_the_verification_code() {
    assert_hidden(&request(), "PairingRequest");
    assert_hidden(&approved(), "ApprovedWithToken");
    assert_hidden(&pending(), "Pending");
}

#[test]
fn the_messages_of_the_code_exchange_hide_the_nonces_and_the_commitment() {
    let nonce = Nonce::from_bytes([0x5a; 32]);
    let commitment = Commitment::new(&[7; 32], &nonce);
    let request = PairingRequest {
        commitment: Some(commitment.clone()),
        ..request()
    };
    let awaiting = PairingStatus::AwaitingReveal {
        host_nonce: nonce.clone(),
        expires_at: "2026-12-07T10:10:00Z".to_owned(),
        approval_id: None,
    };
    let reveal = PairingReveal { device_nonce: nonce.clone() };
    let shown = format!(
        "{nonce:?} {commitment:?} {request:?} {:?} {:?} {:?}",
        Frame::PairingRequest(request.clone()),
        Frame::PairingStatus(awaiting),
        Frame::PairingReveal(reveal)
    );
    let commitment = serde_json::to_string(&commitment).unwrap();
    for secret in ["5a5a", "90, 90", commitment.trim_matches('"'), &verification_code(&[7; 32], &nonce, &nonce)] {
        assert!(!shown.contains(secret), "{shown}");
    }
    for kind in ["Nonce(..)", "Commitment(..)", "AwaitingReveal", "PairingReveal"] {
        assert!(shown.contains(kind), "{shown}");
    }
}

#[test]
fn frames_hide_tokens_pairing_messages_and_text() {
    assert_hidden(&Frame::Auth(SECRET.to_owned()), "Auth");
    assert_hidden(&Frame::PairingRequest(request()), "PairingRequest");
    assert_hidden(&Frame::PairingStatus(approved()), "PairingStatus");
    assert_hidden(&Frame::Text(SECRET.to_owned()), "Text");
    assert_hidden(
        &Frame::Sequenced {
            seq: 7,
            text: SECRET.to_owned(),
        },
        "Sequenced",
    );
}

#[test]
fn a_decoder_holding_half_a_message_hides_it() {
    let mut decoder = FrameDecoder::default();
    let mut part = vec![0];
    part.extend_from_slice(SECRET.as_bytes());
    assert_eq!(decoder.decode(&part), Ok(None));
    let bytes = format!("{:?}", SECRET.as_bytes());
    assert!(!format!("{decoder:?}").contains(bytes.trim_matches(['[', ']'])));
}
