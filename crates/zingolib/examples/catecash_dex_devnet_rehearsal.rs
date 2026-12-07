//! One-time funded Devnet rehearsal with the standard test wallet copy.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};
use zingolib::config::{ChainType, ClientConfig, WalletConfig};
use zingolib::lightclient::LightClient;
use zingolib::wallet::transparent::DexIntentAcceptance;

const RELAY: &str = "https://relay-devnet.catecash.com";
const SELLER: &str = "yPvGkHo36P4Nn5vjxv5sM3jP3rngvHiSH3v";
const BUYER: &str = "yPbmJugVN3jtgNQWMmGHWnCoTnRiHMo14mZ";

fn request(path: &str, body: Option<&Value>) -> Result<Value, String> {
    let mut command = Command::new("curl");
    command.args(["-sS", "--max-time", "15", "--write-out", "\n%{http_code}"]);
    if let Some(body) = body {
        command.args(["-X", "POST", "-H", "content-type: application/json"]);
        command.args(["--data-binary", &body.to_string()]);
    }
    let output = command
        .arg(format!("{RELAY}{path}"))
        .output()
        .map_err(|error| format!("HTTP request failed: {error}"))?;
    if !output.status.success() {
        return Err("Devnet HTTP request failed".into());
    }
    let output = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    let (body, code) = output
        .rsplit_once('\n')
        .ok_or("Devnet HTTP status missing")?;
    if !code.starts_with('2') {
        return Err(format!(
            "Devnet endpoint {path} returned HTTP {code}: {body}"
        ));
    }
    serde_json::from_str(body).map_err(|error| error.to_string())
}

fn string<'a>(value: &'a Value, name: &str) -> Result<&'a str, String> {
    value[name]
        .as_str()
        .ok_or_else(|| format!("missing {name}"))
}

fn height(value: &Value, name: &str) -> Result<u32, String> {
    value[name]
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .ok_or_else(|| format!("missing {name}"))
}

async fn wait_for_intent(client: &mut LightClient, txid: &str) -> Result<Value, String> {
    for _ in 0..180 {
        if let Ok(intent) = request(&format!("/dex/intents/{txid}/ready"), None) {
            client
                .sync_to_tip_and_await()
                .await
                .map_err(|error| error.to_string())?;
            if height(&intent, "confirmations")? >= 10 {
                return Ok(intent);
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    Err("intent did not reach ten confirmed blocks".into())
}

async fn run() -> Result<(), String> {
    if std::env::var("DEX_DEVNET_BROADCAST").as_deref() != Ok("1") {
        return Err("DEX_DEVNET_BROADCAST=1 is required".into());
    }
    let wallet = std::env::var("DEX_DEVNET_WALLET_COPY")
        .map_err(|_| "DEX_DEVNET_WALLET_COPY is required")?;
    let wallet = Path::new(&wallet);
    let wallet_dir = wallet.parent().ok_or("wallet copy has no parent")?;
    let wallet_name = wallet
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("wallet copy name is invalid")?;
    let indexer = "https://wallet-devnet.catecash.com:443"
        .parse()
        .map_err(|error| format!("indexer URI: {error}"))?;
    let config = ClientConfig::builder()
        .set_chain_type(ChainType::CatecashDevnet)
        .set_wallet_dir(wallet_dir.to_path_buf())
        .set_wallet_name(wallet_name.to_owned())
        .set_wallet_config(WalletConfig::Read)
        .set_indexer_uri(indexer)
        .build()
        .map_err(|error| error.to_string())?;
    let mut client = LightClient::new(config, false)
        .await
        .map_err(|error| error.to_string())?;
    client
        .sync_to_tip_and_await()
        .await
        .map_err(|error| error.to_string())?;
    let resumed = std::env::var("DEX_DEVNET_INTENT_TXID").ok();
    let txid = if let Some(txid) = &resumed {
        txid.clone()
    } else {
        let relay = request("/status", None)?;
        let expiry = height(&relay, "tip")?.saturating_add(500);
        let balance = request(&format!("/balance/{SELLER}"), None)?;
        let nonce = string(&balance, "nextNonce")?;
        let txid = client
            .send_dex_intent(SELLER, "IOSDVQ", "1", nonce, "5000", expiry, 2_000)
            .await
            .map_err(|error| error.to_string())?;
        client.flush().await.map_err(|error| error.to_string())?;
        println!("Rust wallet broadcast intent: {txid}");
        txid.to_string()
    };
    let intent = wait_for_intent(&mut client, &txid).await?;
    let accepted = DexIntentAcceptance::from_relay(
        &txid,
        string(&intent, "seller")?,
        string(&intent, "ticker")?,
        string(&intent, "amount")?,
        string(&intent, "nonce")?,
        string(&intent, "priceCatemoto")?,
        height(&intent, "expiryHeight")?,
        height(&intent, "acceptedHeight")?,
        height(&intent, "scannedHeight")?,
        string(&intent, "scannedHash")?,
        height(&intent, "confirmations")?,
    )
    .map_err(|error| error.to_string())?;
    let offer = if resumed.is_some() {
        let row = request(&format!("/dex/offers/{txid}"), None)?;
        serde_json::from_value(row["offer"].clone()).map_err(|error| error.to_string())?
    } else {
        request(&format!("/dex/intents/{txid}/list"), Some(&json!({})))?;
        let offer = client
            .wallet()
            .read()
            .await
            .sign_dex_offer(SELLER, &accepted)
            .map_err(|error| error.to_string())?;
        request("/dex/offers", Some(&json!({ "offer": offer })))?;
        println!("Rust wallet signed offer: {txid}");
        offer
    };
    let fill = client
        .complete_dex_fill(BUYER, &accepted, &offer)
        .await
        .map_err(|error| error.to_string())?;
    let submission = serde_json::to_value(fill).map_err(|error| error.to_string())?;
    let mut result = None;
    for _ in 0..40 {
        match request(&format!("/dex/offers/{txid}/fill"), Some(&submission)) {
            Ok(value) => {
                result = Some(value);
                break;
            }
            Err(error) if error.contains("relay_stale") => {
                let status = request(&format!("/dex/offers/{txid}/status"), None)?;
                if string(&status, "status")? != "open" {
                    result = Some(status);
                    break;
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            Err(error) => return Err(error),
        }
    }
    let result = result.ok_or("relay remained stale for every fill attempt")?;
    println!("DEX broadcast fill: {}", string(&result, "txid")?);
    for _ in 0..180 {
        let status = request(&format!("/dex/offers/{txid}/status"), None)?;
        if string(&status, "status")? == "complete" {
            let indexed = request(&format!("/intent/{txid}"), None)?;
            if string(&indexed, "status")? == "filled" {
                println!("Native fill and relay accounting complete: {txid}");
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    Err("fill was not complete in relay accounting".into())
}

#[tokio::main]
async fn main() -> Result<(), String> {
    run().await
}
