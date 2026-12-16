//! One-time funded Devnet rehearsal with the standard test wallet copy.
//! Set DEX_DEVNET_INTENT_TXID and DEX_DEVNET_SIGN_ONLY=1 to resume an
//! accepted, unsigned offer and stop before any buyer fill.
//! Set DEX_DEVNET_SPEND_OPEN_OFFER=1 with an open DEX_DEVNET_INTENT_TXID to
//! spend the seller's smallest eligible coin to the independent buyer for a
//! Devnet spent-input rejection rehearsal.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};
use zingolib::config::{ChainType, ClientConfig, WalletConfig};
use zingolib::lightclient::LightClient;
use zingolib::wallet::WalletSettings;
use zingolib::wallet::transparent::DexIntentAcceptance;
use zl_netutils::TransparentIndexer as _;
use zl_netutils::lightwallet_protocol::GetAddressUtxosArg;

const RELAY: &str = "https://relay-devnet.catecash.com";
const SELLER: &str = "yPvGkHo36P4Nn5vjxv5sM3jP3rngvHiSH3v";
const BUYER: &str = "yPbmJugVN3jtgNQWMmGHWnCoTnRiHMo14mZ";

async fn open_wallet(
    path: &Path,
    config: WalletConfig,
    overwrite: bool,
) -> Result<LightClient, String> {
    let wallet_dir = path.parent().ok_or("wallet has no parent")?;
    let wallet_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("wallet name is invalid")?;
    let indexer = "https://wallet-devnet.catecash.com:443"
        .parse()
        .map_err(|error| format!("indexer URI: {error}"))?;
    let config = ClientConfig::builder()
        .set_chain_type(ChainType::CatecashDevnet)
        .set_wallet_dir(wallet_dir.to_path_buf())
        .set_wallet_name(wallet_name.to_owned())
        .set_wallet_config(config)
        .set_indexer_uri(indexer)
        .build()
        .map_err(|error| error.to_string())?;
    LightClient::new(config, overwrite)
        .await
        .map_err(|error| error.to_string())
}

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

async fn independent_buyer(
    client: &mut LightClient,
    resume: bool,
) -> Result<(LightClient, String), String> {
    let path = if let Ok(wallet) = std::env::var("DEX_DEVNET_BUYER_WALLET") {
        PathBuf::from(wallet)
    } else {
        let directory = std::env::var("DEX_DEVNET_BUYER_DIR")
            .map_err(|_| "DEX_DEVNET_BUYER_DIR is required")?;
        Path::new(&directory).join("catecash-buyer-wallet.dat")
    };
    let existing = path.exists();
    if resume && !existing {
        return Err("the independent buyer wallet is missing on resume".into());
    }
    let config = if existing {
        WalletConfig::Read
    } else {
        WalletConfig::NewSeed {
            no_of_accounts: NonZeroU32::new(1).ok_or("account count is invalid")?,
            chain_height: height(&request("/status", None)?, "tip")?,
            wallet_settings: WalletSettings::default(),
        }
    };
    let mut buyer = open_wallet(&path, config, false).await?;
    let address = buyer.transparent_addresses_json().await[0]["encoded_address"]
        .as_str()
        .ok_or("independent wallet has no transparent address")?
        .to_owned();
    buyer.flush().await.map_err(|error| error.to_string())?;
    if !resume {
        fund_independent_buyer(client, &mut buyer, &address).await?;
    }
    Ok((buyer, address))
}

async fn fund_independent_buyer(
    seller: &mut LightClient,
    buyer: &mut LightClient,
    buyer_address: &str,
) -> Result<(), String> {
    let (_, mut indexer) = buyer
        .server_connection()
        .map_err(|error| error.to_string())?;
    for attempt in 0..180 {
        let tip = height(&request("/status", None)?, "tip")?;
        let utxos = indexer
            .get_address_utxos(
                GetAddressUtxosArg {
                    addresses: vec![buyer_address.to_owned()],
                    start_height: 0,
                    max_entries: 0,
                },
                Duration::from_secs(15),
            )
            .await
            .map_err(|error| error.to_string())?;
        if attempt == 0
            && !utxos
                .address_utxos
                .iter()
                .any(|utxo| utxo.value_zat == 5_000)
        {
            let buyer_pubkey = buyer
                .wallet()
                .read()
                .await
                .dex_public_key(buyer_address)
                .map_err(|error| error.to_string())?;
            let funding_txid = seller
                .send_dex_buyer_funding(SELLER, &buyer_pubkey, 5_000, 3_000)
                .await
                .map_err(|error| error.to_string())?;
            seller.flush().await.map_err(|error| error.to_string())?;
            println!("Funded independent Devnet buyer: {funding_txid}");
        }
        if utxos.address_utxos.iter().any(|utxo| {
            utxo.value_zat == 5_000
                && u32::try_from(utxo.height)
                    .ok()
                    .is_some_and(|height| tip.saturating_sub(height) >= 9)
        }) {
            buyer
                .sync_to_tip_and_await()
                .await
                .map_err(|error| error.to_string())?;
            buyer.flush().await.map_err(|error| error.to_string())?;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    Err("independent buyer funding did not reach ten blocks".into())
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
    let mut client = open_wallet(wallet, WalletConfig::Read, false).await?;
    client
        .sync_to_tip_and_await()
        .await
        .map_err(|error| error.to_string())?;
    let resumed = std::env::var("DEX_DEVNET_INTENT_TXID").ok();
    let sign_only = std::env::var("DEX_DEVNET_SIGN_ONLY").as_deref() == Ok("1");
    let spend_open_offer = std::env::var("DEX_DEVNET_SPEND_OPEN_OFFER").as_deref() == Ok("1");
    if spend_open_offer {
        let id = resumed
            .as_deref()
            .ok_or("DEX_DEVNET_INTENT_TXID is required")?;
        let row = request(&format!("/dex/offers/{id}"), None)?;
        if row["status"] != "open" {
            return Err("offer is not open for spent-input rehearsal".into());
        }
        let (buyer, buyer_address) = independent_buyer(&mut client, true).await?;
        let buyer_pubkey = buyer
            .wallet()
            .read()
            .await
            .dex_public_key(&buyer_address)
            .map_err(|error| error.to_string())?;
        let spend_txid = client
            .send_dex_buyer_funding(SELLER, &buyer_pubkey, 1_000, 3_000)
            .await
            .map_err(|error| format!("{error:?}"))?;
        client.flush().await.map_err(|error| error.to_string())?;
        println!("Seller self-spend for offer {id}: {spend_txid}");
        return Ok(());
    }
    let independent = std::env::var("DEX_DEVNET_INDEPENDENT_BUYER").as_deref() == Ok("1");
    let (mut buyer_client, buyer_address) = if independent {
        let (buyer, address) = independent_buyer(&mut client, resumed.is_some()).await?;
        (Some(buyer), address)
    } else {
        (None, BUYER.to_owned())
    };
    if std::env::var("DEX_DEVNET_FUND_ONLY").as_deref() == Ok("1") {
        if !independent {
            return Err("DEX_DEVNET_INDEPENDENT_BUYER=1 is required for fund-only".into());
        }
        return Ok(());
    }
    let txid = if let Some(txid) = &resumed {
        txid.clone()
    } else {
        let relay = request("/status", None)?;
        let expiry = height(&relay, "tip")?.saturating_add(500);
        let balance = request(&format!("/balance/{SELLER}"), None)?;
        let nonce = string(&balance, "nextNonce")?;
        let price = if independent { "1000" } else { "5000" };
        let txid = client
            .send_dex_intent(SELLER, "IOSDVQ", "1", nonce, price, expiry, 2_000)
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
    let existing = if resumed.is_some() {
        let row = request(&format!("/dex/offers/{txid}"), None)?;
        row.get("offer").filter(|value| !value.is_null()).cloned()
    } else {
        None
    };
    let offer = if let Some(existing) = existing {
        serde_json::from_value(existing).map_err(|error| error.to_string())?
    } else {
        request(&format!("/dex/intents/{txid}/list"), Some(&json!({})))?;
        let offer = client
            .wallet()
            .read()
            .await
            .sign_dex_offer(SELLER, &accepted, 2_000)
            .map_err(|error| error.to_string())?;
        request("/dex/offers", Some(&json!({ "offer": offer })))?;
        println!("Rust wallet signed offer: {txid}");
        offer
    };
    if sign_only {
        println!("Rust wallet listed accepted offer: {txid}");
        return Ok(());
    }
    let buyer = if let Some(buyer) = buyer_client.as_mut() {
        buyer
            .sync_to_tip_and_await()
            .await
            .map_err(|error| error.to_string())?;
        &*buyer
    } else {
        &client
    };
    let fill = buyer
        .complete_dex_fill(&buyer_address, &accepted, &offer)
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
