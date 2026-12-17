use std::net::SocketAddrV4;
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

const RELAY: &str = "https://relay-testnet.catecash.com";
const SELLER: &str = "EMFqxgGMwzAV36V1HiP9M5U4gY981x7CNMD";
const GENESIS: &str = "15999c77e978a180c2f3fe2ec8478f8123e5c923f20bedaaf1b156fc38c4dda2";
const TICKER: &str = "IOSROUND";
const WALLET_DIR: &str = "../../../../.local/catecash-test-wallets/testnet";
const OPT_IN: &str = "1";
const HTTP_SUCCESS_PREFIX: char = '2';
const HTTP_TIMEOUT_SECONDS: u64 = 15;
const POLL_INTERVAL_SECONDS: u64 = 5;
const STALE_RETRY_SECONDS: u64 = 3;
const POLL_ATTEMPTS: usize = 180;
const FILL_RETRY_ATTEMPTS: usize = 40;
const FIRST_ATTEMPT: usize = 0;
const START_HEIGHT: u64 = 0;
const ALL_UTXOS: u32 = 0;
const BUYER_FUNDING_ZAT: u64 = 5_000;
const BUYER_FUNDING_UTXO_ZAT: i64 = BUYER_FUNDING_ZAT as i64;
const BUYER_FUNDING_FEE_ZAT: u64 = 3_000;
const INTENT_FEE_ZAT: u64 = 2_000;
const INTENT_ANCHOR_ZAT: u64 = INTENT_FEE_ZAT;
const INTENT_AMOUNT: &str = "1";
const INTENT_PRICE_CATEMOTO: &str = "1000";
const INTENT_LIFETIME_BLOCKS: u32 = 500;
const REQUIRED_CONFIRMATIONS: u32 = 10;
const FIRST_CONFIRMATION: u32 = 1;
const INTENT_ANCHOR_VOUT: u32 = 1;
const TXID_HEX_LEN: usize = 64;
const HTTP_NOT_FOUND: &str = "404";

fn wallet_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(WALLET_DIR)
        .join(name)
}

fn relay() -> String {
    std::env::var("DEX_TESTNET_RELAY").unwrap_or_else(|_| RELAY.to_owned())
}

fn request_url_for(path: &str, dex: Option<&str>, relay: &str) -> Result<String, String> {
    if let Some(dex_path) = path.strip_prefix("/dex/") {
        if let Some(base) = dex {
            let address = base
                .strip_prefix("http://")
                .and_then(|host| host.parse::<SocketAddrV4>().ok())
                .filter(|socket| socket.ip().is_loopback())
                .ok_or("DEX_TESTNET_DEX must be an IPv4 loopback HTTP address with port")?;
            return Ok(format!("http://{address}/{dex_path}"));
        }
    }
    Ok(format!("{}{path}", relay.trim_end_matches('/')))
}

fn request_url(path: &str) -> Result<String, String> {
    request_url_for(
        path,
        std::env::var("DEX_TESTNET_DEX").ok().as_deref(),
        &relay(),
    )
}

fn status() -> Result<Value, String> {
    let value = request("/status", None)?;
    let activation = value["intentActivationHeight"].as_u64();
    let tip = value["tip"].as_u64();
    if value["network"] != "testnet"
        || value["genesis"] != GENESIS
        || !matches!((activation, tip), (Some(activation), Some(tip)) if tip >= activation)
        || value["scannedHeight"].as_u64() != tip
    {
        return Err("Testnet intent backend is inactive or mismatched".into());
    }
    Ok(value)
}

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
    let indexer = std::env::var("DEX_TESTNET_INDEXER")
        .unwrap_or_else(|_| "https://wallet-testnet.catecash.com:443".to_owned())
        .parse()
        .map_err(|error| format!("indexer URI: {error}"))?;
    let config = ClientConfig::builder()
        .set_chain_type(ChainType::CatecashTestnet)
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
    command.args([
        "-sS",
        "--max-time",
        &HTTP_TIMEOUT_SECONDS.to_string(),
        "--noproxy",
        "127.0.0.1",
        "--write-out",
        "\n%{http_code}",
    ]);
    if let Some(body) = body {
        command.args(["-X", "POST", "-H", "content-type: application/json"]);
        command.args(["--data-binary", &body.to_string()]);
    }
    let output = command
        .arg(request_url(path)?)
        .output()
        .map_err(|error| format!("HTTP request failed: {error}"))?;
    if !output.status.success() {
        return Err("Testnet HTTP request failed".into());
    }
    let output = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    let (body, code) = output
        .rsplit_once('\n')
        .ok_or("Testnet HTTP status missing")?;
    if !code.starts_with(HTTP_SUCCESS_PREFIX) {
        return Err(format!(
            "Testnet endpoint {path} returned HTTP {code}: {body}"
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
    let path = wallet_path("dex-independent-buyer-wallet.dat");
    let existing = path.exists();
    if resume && !existing {
        return Err("the independent buyer wallet is missing on resume".into());
    }
    let config = if existing {
        WalletConfig::Read
    } else {
        WalletConfig::NewSeed {
            no_of_accounts: NonZeroU32::MIN,
            chain_height: height(&status()?, "tip")?,
            wallet_settings: WalletSettings::default(),
        }
    };
    let mut buyer = open_wallet(&path, config, false).await?;
    let addresses = buyer.transparent_addresses_json().await;
    let address = addresses
        .members()
        .next()
        .and_then(|entry| entry["encoded_address"].as_str())
        .ok_or("independent wallet has no transparent address")?
        .to_owned();
    if address == SELLER {
        return Err("buyer and seller wallet addresses match".into());
    }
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
    for attempt in FIRST_ATTEMPT..POLL_ATTEMPTS {
        let tip = height(&status()?, "tip")?;
        let utxos = indexer
            .get_address_utxos(
                GetAddressUtxosArg {
                    addresses: vec![buyer_address.to_owned()],
                    start_height: START_HEIGHT,
                    max_entries: ALL_UTXOS,
                },
                Duration::from_secs(HTTP_TIMEOUT_SECONDS),
            )
            .await
            .map_err(|error| error.to_string())?;
        if attempt == FIRST_ATTEMPT
            && !utxos
                .address_utxos
                .iter()
                .any(|utxo| utxo.value_zat == BUYER_FUNDING_UTXO_ZAT)
        {
            let buyer_pubkey = buyer
                .wallet()
                .read()
                .await
                .dex_public_key(buyer_address)
                .map_err(|error| error.to_string())?;
            let funding_txid = seller
                .send_dex_buyer_funding(
                    SELLER,
                    &buyer_pubkey,
                    BUYER_FUNDING_ZAT,
                    BUYER_FUNDING_FEE_ZAT,
                )
                .await
                .map_err(|error| format!("{error:?}"))?;
            seller.flush().await.map_err(|error| error.to_string())?;
            println!("Funded independent Testnet buyer: {funding_txid}");
        }
        if utxos.address_utxos.iter().any(|utxo| {
            utxo.value_zat == BUYER_FUNDING_UTXO_ZAT
                && u32::try_from(utxo.height).ok().is_some_and(|height| {
                    tip.saturating_sub(height) >= REQUIRED_CONFIRMATIONS - FIRST_CONFIRMATION
                })
        }) {
            buyer
                .sync_to_tip_and_await()
                .await
                .map_err(|error| error.to_string())?;
            buyer.flush().await.map_err(|error| error.to_string())?;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(POLL_INTERVAL_SECONDS)).await;
    }
    Err("independent buyer funding did not reach ten blocks".into())
}

async fn wait_for_intent(client: &mut LightClient, txid: &str) -> Result<Value, String> {
    for _ in FIRST_ATTEMPT..POLL_ATTEMPTS {
        if let Ok(intent) = request(&format!("/dex/intents/{txid}/ready"), None) {
            client
                .sync_to_tip_and_await()
                .await
                .map_err(|error| error.to_string())?;
            if height(&intent, "confirmations")? >= REQUIRED_CONFIRMATIONS {
                return Ok(intent);
            }
        }
        tokio::time::sleep(Duration::from_secs(POLL_INTERVAL_SECONDS)).await;
    }
    Err("intent did not reach ten confirmed blocks".into())
}

fn verify_indexed_intent(txid: &str, intent: &Value) -> Result<(), String> {
    let id = format!("{txid}:{INTENT_ANCHOR_VOUT}");
    let indexed = request(&format!("/intent/{txid}"), None)?;
    if indexed["id"] != id
        || indexed["status"] != "accepted"
        || indexed["network"] != "testnet"
        || indexed["seller"] != intent["seller"]
        || indexed["ticker"] != intent["ticker"]
        || indexed["amount"] != intent["amount"]
        || indexed["nonce"] != intent["nonce"]
        || indexed["priceCatemoto"] != intent["priceCatemoto"]
        || indexed["expiryHeight"] != intent["expiryHeight"]
        || indexed["acceptedHeight"] != intent["acceptedHeight"]
    {
        return Err("indexed seller and ticker intent was not active".into());
    }
    println!("Confirmed indexed seller and ticker intent: {id}");
    Ok(())
}

async fn run() -> Result<(), String> {
    if std::env::var("DEX_TESTNET_BROADCAST").as_deref() != Ok(OPT_IN) {
        return Err("DEX_TESTNET_BROADCAST=1 is required".into());
    }
    status()?;
    if !request("/dex/offers", None)?.is_array() {
        return Err("Testnet DEX offer route is unavailable".into());
    }
    let wallet = wallet_path("catecash-testnet-wallet.dat");
    if !wallet.is_file() {
        return Err("dedicated Testnet seller wallet is missing".into());
    }
    let mut client = open_wallet(&wallet, WalletConfig::Read, false).await?;
    if !client
        .transparent_addresses_json()
        .await
        .members()
        .any(|address| address["encoded_address"] == SELLER)
    {
        return Err("dedicated Testnet seller address mismatch".into());
    }
    client
        .sync_to_tip_and_await()
        .await
        .map_err(|error| error.to_string())?;
    let resumed = std::env::var("DEX_TESTNET_INTENT_TXID").ok();
    if resumed.as_deref().is_some_and(|txid| {
        txid.len() != TXID_HEX_LEN
            || !txid
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    }) {
        return Err("DEX_TESTNET_INTENT_TXID must be a lowercase transaction ID".into());
    }
    let resuming = resumed.is_some();
    let sign_only = std::env::var("DEX_TESTNET_SIGN_ONLY").as_deref() == Ok(OPT_IN);
    let (mut buyer_client, buyer_address) = independent_buyer(&mut client, resuming).await?;
    if std::env::var("DEX_TESTNET_FUND_ONLY").as_deref() == Ok(OPT_IN) {
        return Ok(());
    }
    let txid = if let Some(txid) = resumed {
        txid
    } else {
        let relay = status()?;
        let expiry = height(&relay, "tip")?.saturating_add(INTENT_LIFETIME_BLOCKS);
        let balance = request(&format!("/balance/{SELLER}"), None)?;
        let nonce = string(&balance, "nextNonce")?;
        let txid = client
            .send_dex_intent(
                SELLER,
                TICKER,
                INTENT_AMOUNT,
                nonce,
                INTENT_PRICE_CATEMOTO,
                expiry,
                INTENT_FEE_ZAT,
            )
            .await
            .map_err(|error| error.to_string())?;
        client.flush().await.map_err(|error| error.to_string())?;
        println!("Rust wallet broadcast intent: {txid}");
        txid.to_string()
    };
    let intent = wait_for_intent(&mut client, &txid).await?;
    verify_indexed_intent(&txid, &intent)?;
    let accepted = DexIntentAcceptance::from_relay_for_network(
        "testnet",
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
    let existing = if resuming {
        let path = format!("/dex/offers/{txid}");
        match request(&path, None) {
            Ok(mut row) => {
                let offer = row["offer"].take();
                (!offer.is_null()).then_some(offer)
            }
            Err(error)
                if error.starts_with(&format!(
                    "Testnet endpoint {path} returned HTTP {HTTP_NOT_FOUND}:"
                )) =>
            {
                None
            }
            Err(error) => return Err(error),
        }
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
            .sign_dex_offer(SELLER, &accepted, INTENT_ANCHOR_ZAT)
            .map_err(|error| error.to_string())?;
        request("/dex/offers", Some(&json!({ "offer": offer })))?;
        println!("Rust wallet signed offer: {txid}");
        offer
    };
    if sign_only {
        println!("Rust wallet listed accepted offer: {txid}");
        return Ok(());
    }
    buyer_client
        .sync_to_tip_and_await()
        .await
        .map_err(|error| error.to_string())?;
    let fill = buyer_client
        .complete_dex_fill(&buyer_address, &accepted, &offer)
        .await
        .map_err(|error| error.to_string())?;
    let submission = json!({ "buyer": fill.buyer, "rawHex": fill.raw_hex });
    let mut result = None;
    for _ in FIRST_ATTEMPT..FILL_RETRY_ATTEMPTS {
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
                tokio::time::sleep(Duration::from_secs(STALE_RETRY_SECONDS)).await;
            }
            Err(error) => return Err(error),
        }
    }
    let result = result.ok_or("relay remained stale for every fill attempt")?;
    println!("DEX broadcast fill: {}", string(&result, "txid")?);
    for _ in FIRST_ATTEMPT..POLL_ATTEMPTS {
        let status = request(&format!("/dex/offers/{txid}/status"), None)?;
        if string(&status, "status")? == "complete" {
            let indexed = request(&format!("/intent/{txid}"), None)?;
            if string(&indexed, "status")? == "filled" {
                println!("Native fill and relay accounting complete: {txid}");
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_secs(POLL_INTERVAL_SECONDS)).await;
    }
    Err("fill was not complete in relay accounting".into())
}

#[tokio::main]
async fn main() -> Result<(), String> {
    run().await
}

#[cfg(test)]
mod tests {
    use super::request_url_for;

    #[test]
    fn private_dex_tunnel_strips_only_the_dex_prefix() {
        let relay = "https://relay-testnet.catecash.com";
        let tunnel = Some("http://127.0.0.1:38090");
        assert_eq!(
            request_url_for("/dex/offers", tunnel, relay).expect("loopback tunnel is valid"),
            "http://127.0.0.1:38090/offers"
        );
        assert_eq!(
            request_url_for("/intent/ab", tunnel, relay).expect("public token route is valid"),
            "https://relay-testnet.catecash.com/intent/ab"
        );
        assert!(request_url_for("/dex/offers", Some("http://0.0.0.0:38090"), relay).is_err());
    }
}
