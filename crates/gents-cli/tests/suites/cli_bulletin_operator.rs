use std::fs;

use crate::support::{run_cli_failure_stderr, run_cli_text, run_init_json};
use anyhow::{Context as _, Result};
use defra_node::vera_embedded::DeviceKey;
use gents_store::local::document_acp::sealed_bulletin::MAX_POST_PAYLOAD_BYTES;

#[test]
fn local_operator_round_trips_a_hybrid_signed_bulletin_across_processes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("vera-home");
    let home_arg = home.to_str().context("test home path")?;
    run_init_json(
        temp.path(),
        &[
            "--home",
            home_arg,
            "--node-name",
            "bulletin-operator",
            "--document-acp",
            "vera",
            "--vera-sealed-bulletin",
            "--backend-preset",
            "openrouter",
            "--model-name",
            "fixture",
        ],
    )?;
    let device_key = DeviceKey::generate()?;
    let device = hex::encode(device_key.public_key().as_ref());
    let device_key_path = temp.path().join("device.key");
    fs::write(
        &device_key_path,
        hex::encode(device_key.encode().as_slice()),
    )?;
    let device_key_path = device_key_path.to_str().context("device key path")?;
    let call = |args: &[&str]| {
        let mut command = vec!["utils", "bulletin", "--home", home_arg];
        command.extend_from_slice(args);
        run_cli_text(temp.path(), &command)
    };
    call(&["admit-device", "--device", &device])?;
    call(&["admit-device", "--device", &device])?;
    call(&["enroll-signing-key"])?;
    call(&["enroll-signing-key"])?;
    let possession = call(&[
        "stage-reader",
        "inbox",
        "--device-key",
        device_key_path,
        "--version",
        "1",
    ])?;
    call(&["register", "inbox"])?;
    call(&["enable", "inbox"])?;
    call(&[
        "set-reader",
        "inbox",
        "--device",
        &device,
        "--possession",
        possession.trim(),
    ])?;
    let second_key = DeviceKey::generate()?;
    let second_device = hex::encode(second_key.public_key().as_ref());
    let second_key_path = temp.path().join("second.key");
    fs::write(
        &second_key_path,
        hex::encode(second_key.encode().as_slice()),
    )?;
    call(&["admit-device", "--device", &second_device])?;
    let possession = call(&[
        "stage-reader",
        "inbox",
        "--device-key",
        second_key_path.to_str().context("second key path")?,
        "--version",
        "1",
    ])?;
    let grant = call(&[
        "set-reader",
        "inbox",
        "--device",
        &second_device,
        "--possession",
        possession.trim(),
        "--details",
    ])?;
    let grant: serde_json::Value = serde_json::from_str(&grant)?;
    let grant_fence = grant["fence"].to_string();
    assert_eq!(grant["revision"], grant["fence"]["revision"]);

    let input = temp.path().join("input");
    let envelope = temp.path().join("saved.vsb");
    let output = temp.path().join("opened");
    let sample = b"private bulletin body";
    fs::write(&input, sample)?;
    let input = input.to_str().context("input path")?;
    let envelope = envelope.to_str().context("envelope path")?;
    let output = output.to_str().context("output path")?;
    let seal = |output: &str| {
        call(&[
            "seal",
            "inbox",
            "--recipient",
            &device,
            "--recipient",
            &second_device,
            "--after",
            &grant_fence,
            "--input",
            input,
            "--output",
            output,
        ])
    };
    let sample_envelope = temp.path().join("sample.vsb");
    seal(sample_envelope.to_str().context("sample envelope path")?)?;
    let overhead = fs::read(sample_envelope)?.len() - sample.len();
    let plaintext = vec![0x5a; MAX_POST_PAYLOAD_BYTES - overhead];
    fs::write(input, &plaintext)?;
    seal(envelope)?;
    let encoded = fs::read(envelope)?;
    assert!(encoded.starts_with(b"VSB2"));
    assert_eq!(encoded.len(), MAX_POST_PAYLOAD_BYTES);

    let oversized_output = temp.path().join("oversized.vsb");
    fs::write(input, vec![0x5a; plaintext.len() + 1])?;
    let refused = run_cli_failure_stderr(
        temp.path(),
        &[
            "utils",
            "bulletin",
            "--home",
            home_arg,
            "seal",
            "inbox",
            "--recipient",
            &device,
            "--recipient",
            &second_device,
            "--input",
            input,
            "--output",
            oversized_output
                .to_str()
                .context("oversized envelope path")?,
        ],
    )?;
    assert!(
        refused.contains("encrypted bulletin envelope exceeds"),
        "{refused}"
    );
    assert!(!oversized_output.exists());
    let published: serde_json::Value =
        serde_json::from_str(&call(&["publish", envelope, "--details"])?)?;
    let id = published["id"].as_str().context("certified post id")?;
    let published_fence = published["fence"].to_string();
    assert_eq!(published["revision"], published["fence"]["revision"]);
    let mut digest = [0; 32];
    hex::decode_to_slice(id, &mut digest)?;
    assert_eq!(call(&["publish", envelope])?.trim(), id);
    call(&[
        "open",
        "inbox",
        id,
        "--device",
        &device,
        "--version",
        "1",
        "--after",
        &published_fence,
        "--output",
        output,
    ])?;
    assert_eq!(fs::read(output)?, plaintext);
    let ungranted_key = DeviceKey::generate()?;
    let ungranted_device = hex::encode(ungranted_key.public_key().as_ref());
    let ungranted_key_path = temp.path().join("ungranted.key");
    fs::write(
        &ungranted_key_path,
        hex::encode(ungranted_key.encode().as_slice()),
    )?;
    call(&["admit-device", "--device", &ungranted_device])?;
    call(&[
        "stage-reader",
        "inbox",
        "--device-key",
        ungranted_key_path
            .to_str()
            .context("ungranted device key path")?,
        "--version",
        "1",
    ])?;
    let denied_output = temp.path().join("denied");
    let denied = run_cli_failure_stderr(
        temp.path(),
        &[
            "utils",
            "bulletin",
            "--home",
            home_arg,
            "open",
            "inbox",
            id,
            "--device",
            &ungranted_device,
            "--version",
            "1",
            "--after",
            &published_fence,
            "--output",
            denied_output.to_str().context("denied output path")?,
        ],
    )?;
    assert!(
        denied.contains("invalid sealed bulletin recipient keys"),
        "{denied}"
    );
    assert!(!denied_output.exists());
    assert_eq!(fs::read(output)?, plaintext);
    Ok(())
}
