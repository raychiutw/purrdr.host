//! 協定型別套件單獨就能用，不帶進主機服務。

use purrdr_protocol::{ClientMessage, PROTOCOL_VERSION, ServerMessage};

#[test]
fn messages_decode_without_the_host_service() {
    let hello: ClientMessage = serde_json::from_str(include_str!("../../../protocol/examples/client.hello.json")).unwrap();
    let error: ServerMessage = serde_json::from_str(include_str!("../../../protocol/examples/server.error.invalid-message.json")).unwrap();

    let ClientMessage::Hello(hello) = hello else { panic!("{hello:?}") };
    assert_eq!(hello.protocol_version, PROTOCOL_VERSION);
    let ServerMessage::ErrorMessage(error) = error else { panic!("{error:?}") };
    assert_eq!(error.code, purrdr_protocol::ErrorCode::InvalidMessage);
}

#[test]
fn serde_is_the_only_dependency() {
    let manifest: toml::Table = include_str!("../Cargo.toml").parse().unwrap();
    let dependencies: Vec<_> = manifest["dependencies"].as_table().unwrap().keys().collect();

    assert_eq!(dependencies, ["serde"]);
    for other in ["target", "build-dependencies"] {
        assert!(!manifest.contains_key(other), "{other}");
    }
}
