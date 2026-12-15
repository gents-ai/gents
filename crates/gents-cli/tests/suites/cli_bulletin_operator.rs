use std::fs;

use crate::support::{run_cli_failure_stderr, run_cli_text, run_init_json};
use anyhow::{Context as _, Result};
use defra_node::vera_embedded::DeviceKey;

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
    let grant = call(&[
        "set-reader",
        "inbox",
        "--device",
        &device,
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
    let plaintext = b"private bulletin body";
    fs::write(&input, plaintext)?;
    let input = input.to_str().context("input path")?;
    let envelope = envelope.to_str().context("envelope path")?;
    let output = output.to_str().context("output path")?;
    call(&[
        "seal",
        "inbox",
        "--recipient",
        &device,
        "--after",
        &grant_fence,
        "--input",
        input,
        "--output",
        envelope,
    ])?;
    assert!(fs::read(envelope)?.starts_with(b"VSB2"));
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
