use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let genesis = std::env::args_os().nth(1).ok_or("missing genesis path")?;
    let trust = vera_domain::GenesisTrust::read(Path::new(&genesis))?;
    println!(
        r#"{{"chain_id":{},"consensus_key":"{}"}}"#,
        trust.chain_id,
        vera_domain::encode_consensus_key(&trust.consensus_key)
    );
    Ok(())
}
