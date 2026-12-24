use crate::support::*;

use std::io::{Read, Write};
use std::net::TcpListener;

use anyhow::{Context, Result};
use serde_json::json;

/// A gents cloud that approves each device sign-in at its first poll.
fn approving_cloud(sign_ins: usize) -> Result<(String, std::thread::JoinHandle<Result<()>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = std::thread::spawn(move || {
        for index in 0..sign_ins * 2 {
            let body = if index % 2 == 0 {
                json!({"device_code": "device", "user_code": "USER-CODE",
                    "verification_uri": "http://127.0.0.1/verify", "interval_secs": 0,
                    "expires_in_secs": 600})
            } else {
                json!({"email": "user@example.test", "workspace_id": "workspace",
                    "token": format!("token-{}", index / 2)})
            }
            .to_string();
            let (mut stream, _) = listener.accept()?;
            read_request(&mut stream)?;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )?;
        }
        Ok(())
    });
    Ok((format!("http://{address}"), server))
}

fn read_request(stream: &mut std::net::TcpStream) -> Result<()> {
    let mut request = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        if let Some(head) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..head]).to_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(Ok(0), |length| length.trim().parse::<usize>())?;
            if request.len() >= head + 4 + length {
                return Ok(());
            }
        }
        let read = stream.read(&mut chunk)?;
        anyhow::ensure!(read > 0, "the request ended early");
        request.extend_from_slice(&chunk[..read]);
    }
}

/// The providers of the accounts the home's User holds. `accounts list` leaves
/// out workspace tokens, so the documents themselves are read.
fn stored_providers(home_dir: &std::path::Path) -> Result<Vec<String>> {
    let read = run_cli_json(
        home_dir,
        &[
            "utils",
            "data",
            "query",
            "--collection",
            "OAuthCredential",
            "--field",
            "provider",
        ],
    )?;
    let mut providers = read["results"]
        .as_array()
        .with_context(|| format!("no accounts in {read}"))?
        .iter()
        .map(|row| {
            row["provider"]
                .as_str()
                .map(str::to_owned)
                .with_context(|| format!("no provider in {row}"))
        })
        .collect::<Result<Vec<_>>>()?;
    providers.sort();
    Ok(providers)
}

/// The account of a sign-in is stored by the home's own User, who owns its
/// Node, whether the CLI opens the stopped home or asks its running runtime.
#[nuclei::test(threads = 2)]
async fn the_homes_user_signs_in_an_account_stopped_and_served() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    std::fs::create_dir_all(&home_dir)?;
    run_init_json(&home_dir, &[])?;
    let (cloud, server) = approving_cloud(2)?;
    let sign_in = |provider: &str| {
        run_cli_json(
            &home_dir,
            &[
                "accounts",
                "login",
                "cloud",
                "--cloud",
                &cloud,
                "--provider",
                provider,
            ],
        )
    };

    sign_in("gents-cloud").context("signing in on a stopped home")?;
    assert_eq!(stored_providers(&home_dir)?, ["gents-cloud"]);

    let (serve, _port, _ready) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    sign_in("gents-cloud-served").context("signing in through the running runtime")?;
    assert_eq!(
        stored_providers(&home_dir)?,
        ["gents-cloud", "gents-cloud-served"]
    );
    drop(serve);
    server.join().expect("cloud stub")
}
