use std::{fs, path::Path};

use crate::support::{run_cli_failure_stderr, run_cli_text, run_init_json};
use anyhow::{Context as _, Result};
use defra_node::vera_embedded::{
    AdministrativeRequest, DeviceChange, DeviceKey, OperatorApproval, SignedAdministrativeRequest,
};
use gents_service::home_state::{
    default_data_dir, load_initialized_home_identity, read_init_config,
};
use gents_store::identity::NodeIdentity;
use gents_store::local::{
    backend_protection::ProtectedBackendStore, document_acp::prepare_node_hybrid_enrollment,
    home::lock_home_store, store_key::open_home_store_key,
};
use gents_store::test_support::unreached_deadline_at;

async fn approve(
    owner: &dyn NodeIdentity,
    request: AdministrativeRequest,
) -> Result<SignedAdministrativeRequest> {
    let signature = owner.sign(&request.signing_digest()?).await?;
    Ok(SignedAdministrativeRequest {
        request,
        approvals: vec![OperatorApproval {
            signer: 0,
            signature: hex::encode(signature),
            webauthn: None,
        }],
    })
}

async fn enroll(home: &Path) -> Result<String> {
    let config = read_init_config(home)?.context("initialized home")?;
    let data = default_data_dir(home);
    let owner = load_initialized_home_identity(home, &config)?;
    let lock = lock_home_store(home)?;
    let store_key = open_home_store_key(home, &data).await?;
    let preflight = ProtectedBackendStore::open(&data, &store_key, &lock)
        .await?
        .preflight(&store_key, &owner, config.document_acp)
        .await?;
    let (node, _) = gents::runtime::node_start::start_node(
        preflight,
        &store_key,
        owner.clone(),
        None,
        None,
        gents_tools::surface::ToolCeiling::meta_only(),
        home,
    )
    .await?;
    let device = DeviceKey::generate()?.public_key();
    let hosted = node.embedded_vera().context("embedded Vera")?;
    let expires_at = unreached_deadline_at().timestamp().try_into()?;
    let request = hosted
        .device_request(DeviceChange::Add(device.clone()), expires_at)
        .await?;
    hosted
        .administer(&approve(owner.as_ref(), request).await?)
        .await?;
    let request = prepare_node_hybrid_enrollment(&node, expires_at).await?;
    hosted
        .administer(&approve(owner.as_ref(), request).await?)
        .await?;
    node.shutdown().await?;
    Ok(hex::encode(device.as_ref()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_operator_round_trips_a_hybrid_signed_bulletin_across_processes() -> Result<()> {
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
    let device = enroll(&home).await?;
    let call = |args: &[&str]| {
        let mut command = vec!["utils", "bulletin", "--home", home_arg];
        command.extend_from_slice(args);
        run_cli_text(temp.path(), &command)
    };
    let public = call(&[
        "stage-reader",
        "inbox",
        "--device",
        &device,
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
        "--public-key",
        public.trim(),
    ])?;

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
        "--input",
        input,
        "--output",
        envelope,
    ])?;
    assert!(fs::read(envelope)?.starts_with(b"VSB1"));
    let published = call(&["publish", envelope])?;
    let id = published.trim();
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
        "--output",
        output,
    ])?;
    assert_eq!(fs::read(output)?, plaintext);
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
            &device,
            "--version",
            "1",
            "--output",
            output,
        ],
    )?;
    assert!(denied.contains(&format!("write {output}:")), "{denied}");
    assert_eq!(fs::read(output)?, plaintext);
    Ok(())
}
