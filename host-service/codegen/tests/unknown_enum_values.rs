//! 產生的字串列舉多一個 `unrecognized`,不認得的值解成它，舊 app 不因新值壞掉(spec #116)。

use std::process::Command;

use protocol_codegen::Protocol;
use serde_json::{Value, json};

fn protocol_with(definitions: Value) -> Result<Protocol, String> {
    Protocol::parse(&json!({
        "x-protocol-version": 1,
        "x-excluded-file-locations": [".ssh"],
        "x-temporary-file-locations": ["/tmp"],
        "x-upload-folder": "purrdr-uploads",
        "x-maximum-file-size": 1,
        "x-maximum-file-chunk": 1,
        "$defs": definitions
    }))
}

fn status_protocol() -> Protocol {
    protocol_with(json!({ "Status": { "type": "string", "enum": ["idle", "unknown"] } })).unwrap()
}

#[test]
fn schema_enum_value_named_unrecognized_is_rejected() {
    let error = protocol_with(json!({ "Status": { "type": "string", "enum": ["idle", "unrecognized"] } }))
        .err()
        .expect("unrecognized 保留給不認得的值");

    assert!(error.contains("Status"), "{error}");
}

#[test]
fn swift_enum_falls_back_to_unrecognized_when_decoding_unknown_value() {
    let swift = status_protocol().swift();

    for expected in [
        "        case unrecognized\n",
        "            self = Status(rawValue: value) ?? .unrecognized\n",
    ] {
        assert!(swift.contains(expected), "缺少 {expected}:\n{swift}");
    }
}

/// 有 swiftc(macOS CI、WSL)時實際編譯執行;沒有時略過。
#[test]
fn generated_swift_decodes_unknown_value_as_unrecognized_when_compiled() {
    if Command::new("swiftc").arg("--version").output().is_err() {
        eprintln!("沒有 swiftc,略過");
        return;
    }
    let directory = std::env::temp_dir().join(format!("purrdr-codegen-unknown-enum-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let main = r##"
import Foundation

@main
struct Check {
    static func main() throws {
        let decoder = JSONDecoder()
        let future = try decoder.decode([HostServiceProtocol.Status].self, from: Data(#"["sleeping","unknown","idle"]"#.utf8))
        precondition(future == [.unrecognized, .unknown, .idle], "\(future)")
        print("ok")
    }
}
"##;
    std::fs::write(directory.join("Protocol.swift"), status_protocol().swift()).unwrap();
    std::fs::write(directory.join("Check.swift"), main).unwrap();
    let executable = directory.join("check");

    let compiled = Command::new("swiftc")
        .args(["-parse-as-library", "-o"])
        .arg(&executable)
        .arg(directory.join("Protocol.swift"))
        .arg(directory.join("Check.swift"))
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let run = Command::new(&executable).output().unwrap();

    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "ok", "{}", String::from_utf8_lossy(&run.stderr));
    std::fs::remove_dir_all(&directory).ok();
}
