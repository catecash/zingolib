//! Transparent-only transactions that pay a transparent recipient and
//! carry an OP_RETURN (null-data) output.
//!
//! The `zcash_client_backend` proposal pipeline cannot add a null-data
//! output. The transaction is assembled directly with the upstream
//! [`Builder`]. It spends one wallet-owned transparent output that a
//! preceding deshield funded to the exact amount. It has no change output
//! and no shielded bundle. See `LightClient::propose_send_with_op_return`
//! for the full flow.
//!
//! `LightWallet::op_return_send_fee` sizes the fee before the deshield.
//! `LightWallet::build_op_return_send` builds and records the
//! transaction.

use thiserror::Error;
use zcash_address::ZcashAddress;
use zcash_keys::address::Address;

use zcash_keys::keys::UnifiedSpendingKey;
use zcash_primitives::transaction::builder::{BuildConfig, Builder, BundlePadding};
use zcash_primitives::transaction::{Transaction, TxId};
use zcash_protocol::consensus::Parameters;
use zcash_protocol::consensus::{BlockHeight, BranchId};
use zcash_protocol::value::Zatoshis;
use zcash_transparent::address::TransparentAddress;
use zcash_transparent::builder::TransparentSigningSet;
use zcash_transparent::bundle::{OutPoint, TxOut};
use zcash_transparent::keys::TransparentKeyScope;

#[cfg(test)]
use catecash_standing_sale_writer::build_intent;
pub use catecash_standing_sale_writer::{Coin as DexCoin, SignedIntentOffer};
use pepper_sync::keys::transparent::TransparentAddressId;
use pepper_sync::wallet::KeyIdInterface;
use pepper_sync::wallet::OutputInterface;
use pepper_sync::wallet::TransparentCoin;

use super::LightWallet;
use super::error::{DexSigningError, KeyError, WalletError};
use crate::wallet::utils;

const DEVNET_INTENT_TAG: u8 = 1;
const TESTNET_INTENT_TAG: u8 = 2;
const MAINNET_INTENT_TAG: u8 = 3;
const INTENT_NETWORK_TAG_OFFSET: usize = 6;
const INTENT_RECORD_LEN: usize = 51;
const INTENT_RECORD_PREFIX: &[u8] = b"CATS\x02\x01";

fn dex_intent_tag(chain: crate::config::ChainType) -> Result<u8, DexSigningError> {
    match chain {
        crate::config::ChainType::CatecashDevnet => Ok(DEVNET_INTENT_TAG),
        crate::config::ChainType::CatecashTestnet => Ok(TESTNET_INTENT_TAG),
        crate::config::ChainType::CatecashMainnet => Ok(MAINNET_INTENT_TAG),
        _ => Err(DexSigningError::InvalidTerms),
    }
}

fn dex_intent_tag_for_name(network: &str) -> Result<u8, DexSigningError> {
    match network {
        "devnet" => Ok(DEVNET_INTENT_TAG),
        "testnet" => Ok(TESTNET_INTENT_TAG),
        "mainnet" => Ok(MAINNET_INTENT_TAG),
        _ => Err(DexSigningError::InvalidTerms),
    }
}

fn dex_intent_branch(tag: u8) -> Result<BranchId, DexSigningError> {
    match tag {
        DEVNET_INTENT_TAG => Ok(BranchId::Catecash),
        TESTNET_INTENT_TAG => Ok(BranchId::CatecashTestnet),
        MAINNET_INTENT_TAG => Ok(BranchId::CatecashMainnet),
        _ => Err(DexSigningError::InvalidTerms),
    }
}

#[derive(Clone)]
pub struct DexIntentAcceptance {
    pub txid: TxId,
    pub seller: String,
    pub accepted_height: u32,
    pub scanned_height: u32,
    pub scanned_hash: String,
    pub confirmations: u32,
    pub record: Vec<u8>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DexCompletedFill {
    pub txid: String,
    pub fee_catemoto: String,
    pub required_catemoto: String,
    pub change_catemoto: String,
    pub buyer: DexCoin,
    pub raw_hex: String,
}

/// The selected input covers anchor_zat + fee_zat and returns the exact remainder
/// to the seller in output 2, with change_zat equal to zero for exact funding.
pub struct DexIntentPreview {
    pub raw: Vec<u8>,
    pub fee_zat: u64,
    pub anchor_zat: u64,
    pub funding: DexCoin,
    pub change_zat: u64,
}

struct IntentContext {
    record: Vec<u8>,
    source: TransparentAddress,
    address_id: TransparentAddressId,
    target_height: BlockHeight,
    fee_zat: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum IntentValidation {
    Valid,
    FeeChanged,
    InputUnavailable,
    TransactionExpired,
}

impl DexIntentAcceptance {
    #[allow(clippy::too_many_arguments)]
    pub fn from_relay(
        txid: &str,
        seller: &str,
        ticker: &str,
        amount: &str,
        nonce: &str,
        price_catemoto: &str,
        expiry_height: u32,
        accepted_height: u32,
        scanned_height: u32,
        scanned_hash: &str,
        confirmations: u32,
    ) -> Result<Self, WalletError> {
        Self::from_relay_for_network(
            "devnet",
            txid,
            seller,
            ticker,
            amount,
            nonce,
            price_catemoto,
            expiry_height,
            accepted_height,
            scanned_height,
            scanned_hash,
            confirmations,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_relay_for_network(
        network: &str,
        txid: &str,
        seller: &str,
        ticker: &str,
        amount: &str,
        nonce: &str,
        price_catemoto: &str,
        expiry_height: u32,
        accepted_height: u32,
        scanned_height: u32,
        scanned_hash: &str,
        confirmations: u32,
    ) -> Result<Self, WalletError> {
        let txid = crate::utils::conversion::txid_from_hex_encoded_str(txid)
            .map_err(WalletError::ConversionFailed)?;
        let tag = dex_intent_tag_for_name(network)?;
        let record = catecash_standing_sale_writer::encode_intent_record_for_network(
            tag,
            ticker,
            amount,
            nonce,
            price_catemoto,
            expiry_height,
        )
        .map_err(|_| DexSigningError::InvalidTerms)?;
        if seller.len() != 40
            || !seller.bytes().all(|byte| byte.is_ascii_hexdigit())
            || scanned_hash.len() != 64
            || !scanned_hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(WalletError::TransparentBuild(
                "invalid relay account or block hash".into(),
            ));
        }
        Ok(Self {
            txid,
            seller: seller.to_ascii_lowercase(),
            accepted_height,
            scanned_height,
            scanned_hash: scanned_hash.to_ascii_lowercase(),
            confirmations,
            record,
        })
    }
}

fn dex_coin(coin: &TransparentCoin, pubkey: &[u8]) -> DexCoin {
    let outpoint: OutPoint = coin.output_id().into();
    DexCoin {
        txid: *outpoint.hash(),
        vout: outpoint.n(),
        value_zat: coin.value(),
        pubkey: pubkey.to_vec(),
        script_sig: Vec::new(),
    }
}

fn intent_required(anchor: u64, fee: u64) -> Result<u64, DexSigningError> {
    if anchor < 1_000 || fee == 0 {
        return Err(DexSigningError::InvalidTerms);
    }
    anchor.checked_add(fee).ok_or(DexSigningError::InvalidTerms)
}

/// Compute the canonical Catecash transaction ID from the exact bytes submitted.
pub fn dex_intent_txid(raw: &[u8]) -> Result<TxId, WalletError> {
    let mut bytes = raw;
    let tx = Transaction::read(&mut bytes, BranchId::Catecash)
        .map_err(|_| DexSigningError::InvalidTerms)?;
    let record = tx
        .transparent_bundle()
        .and_then(|bundle| bundle.vout.first())
        .and_then(|output| null_data_payload(output.script_pubkey().0.0.as_slice()))
        .ok_or(DexSigningError::InvalidTerms)?;
    let branch = record
        .get(INTENT_NETWORK_TAG_OFFSET)
        .copied()
        .ok_or(DexSigningError::InvalidTerms)
        .and_then(dex_intent_branch)?;
    if !bytes.is_empty()
        || record.len() != INTENT_RECORD_LEN
        || !record.starts_with(INTENT_RECORD_PREFIX)
        || tx.consensus_branch_id() != branch
    {
        return Err(DexSigningError::InvalidTerms.into());
    }
    Ok(tx.txid())
}

fn verify_signed_dex_intent(
    raw: &[u8],
    record: &[u8],
    seller: &TransparentAddress,
    anchor_zat: u64,
    funding: &DexCoin,
    fee_zat: u64,
    change_zat: u64,
) -> Result<BlockHeight, WalletError> {
    let required = intent_required(anchor_zat, fee_zat)?;
    let change = funding
        .value_zat
        .checked_sub(required)
        .ok_or(DexSigningError::InsufficientFunds)?;
    let branch = record
        .get(INTENT_NETWORK_TAG_OFFSET)
        .copied()
        .ok_or(DexSigningError::InvalidTerms)
        .and_then(dex_intent_branch)?;
    let mut bytes = raw;
    let transaction =
        Transaction::read(&mut bytes, branch).map_err(|_| DexSigningError::InvalidTerms)?;
    let bundle = transaction
        .transparent_bundle()
        .ok_or(DexSigningError::InvalidTerms)?;
    let expected_outputs = if change_zat == 0 { 2 } else { 3 };
    let input = OutPoint::new(funding.txid, funding.vout);
    let seller_script: zcash_transparent::address::Script = seller.script().into();
    if !bytes.is_empty()
        || transaction.consensus_branch_id() != branch
        || change != change_zat
        || bundle.vin.len() != 1
        || bundle.vin[0].prevout() != &input
        || bundle.vout.len() != expected_outputs
        || bundle.vout[0].value() != Zatoshis::ZERO
        || null_data_payload(bundle.vout[0].script_pubkey().0.0.as_slice()).as_deref()
            != Some(record)
        || bundle.vout[1].value().into_u64() != anchor_zat
        || *bundle.vout[1].script_pubkey() != seller_script
        || (change > 0
            && (bundle.vout[2].value().into_u64() != change
                || *bundle.vout[2].script_pubkey() != seller_script))
    {
        return Err(DexSigningError::InvalidTerms.into());
    }
    Ok(transaction.expiry_height())
}

/// The maximum size, in bytes, of an OP_RETURN payload that relays on the
/// network. This is the same limit the upstream transaction builder
/// enforces. Checking it here rejects an oversized payload before any
/// wallet state changes.
pub const MAX_OP_RETURN_BYTES: usize = 80;
const MAX_TYPED_DEVNET_OP_RETURN_BYTES: usize = 106;

/// A validated OP_RETURN payload of at most [`MAX_OP_RETURN_BYTES`] bytes.
///
/// Construct with [`OpReturnData::new`]. The length is checked once, at
/// construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpReturnData {
    bytes: Vec<u8>,
    typed_devnet: bool,
}

impl OpReturnData {
    /// Validates `data` and wraps it. Fails if `data` exceeds the relay
    /// limit.
    pub fn new(data: Vec<u8>) -> Result<Self, OpReturnDataError> {
        if data.len() > MAX_OP_RETURN_BYTES {
            return Err(OpReturnDataError::TooLong {
                len: data.len(),
                max: MAX_OP_RETURN_BYTES,
            });
        }
        Ok(Self {
            bytes: data,
            typed_devnet: false,
        })
    }

    fn typed_devnet(data: Vec<u8>) -> Result<Self, OpReturnDataError> {
        if data.len() > MAX_TYPED_DEVNET_OP_RETURN_BYTES {
            return Err(OpReturnDataError::TooLong {
                len: data.len(),
                max: MAX_TYPED_DEVNET_OP_RETURN_BYTES,
            });
        }
        Ok(Self {
            bytes: data,
            typed_devnet: true,
        })
    }

    /// The validated payload bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn payload_limit_for(
        &self,
        chain_type: crate::config::ChainType,
    ) -> Result<usize, WalletError> {
        if self.typed_devnet {
            if chain_type != crate::config::ChainType::CatecashDevnet {
                return Err(WalletError::TransparentBuild(
                    "typed CAT2 output requires Catecash Devnet".into(),
                ));
            }
            Ok(MAX_TYPED_DEVNET_OP_RETURN_BYTES)
        } else {
            Ok(MAX_OP_RETURN_BYTES)
        }
    }
}

pub const OP_RETURN: u8 = 0x6a;
const MAX_DIRECT_PUSH: u8 = 0x4b;
pub(crate) const OP_PUSHDATA1: u8 = 0x4c;
const OP_PUSHDATA2: u8 = 0x4d;

pub(crate) fn null_data_payload(script: &[u8]) -> Option<Vec<u8>> {
    let Some((&OP_RETURN, mut rest)) = script.split_first() else {
        return None;
    };
    let mut payload = Vec::new();
    while let Some((&opcode, tail)) = rest.split_first() {
        let (length, tail) = match opcode {
            0..=MAX_DIRECT_PUSH => (usize::from(opcode), tail),
            OP_PUSHDATA1 => {
                let (&length, tail) = tail.split_first()?;
                (usize::from(length), tail)
            }
            OP_PUSHDATA2 => {
                let (length, tail) = tail.split_first_chunk()?;
                (usize::from(u16::from_le_bytes(*length)), tail)
            }
            _ => return None,
        };
        payload.extend_from_slice(tail.get(..length)?);
        rest = tail.get(length..)?;
    }
    Some(payload)
}

pub(crate) fn op_return_texts(transaction: &Transaction) -> Vec<String> {
    transaction
        .transparent_bundle()
        .into_iter()
        .flat_map(|bundle| bundle.vout.iter())
        .filter_map(|out| null_data_payload(out.script_pubkey().0.0.as_slice()))
        .filter_map(|payload| String::from_utf8(payload).ok())
        .collect()
}

/// Error constructing an [`OpReturnData`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum OpReturnDataError {
    /// Payload exceeds the OP_RETURN relay limit.
    #[error("OP_RETURN payload is {len} bytes, exceeds the {max}-byte limit")]
    TooLong { len: usize, max: usize },
}

/// The build configuration for a transparent-only transaction. Every
/// shielded anchor is absent.
fn transparent_only_build_config() -> BuildConfig {
    BuildConfig::Standard {
        sapling_anchor: None,
        orchard_anchor: None,
        ironwood_anchor: None,
        orchard_padding: BundlePadding::DEFAULT,
        ironwood_padding: BundlePadding::DEFAULT,
    }
}

fn p2pkh_address(
    network: zcash_protocol::consensus::NetworkType,
    encoded: &str,
) -> Result<TransparentAddress, WalletError> {
    let parsed = ZcashAddress::try_from_encoded(encoded)
        .map_err(|e| WalletError::TransparentBuild(e.to_string()))?;
    let address = parsed
        .convert_if_network::<Address>(network)
        .map_err(|e| WalletError::TransparentBuild(format!("address network: {e:?}")))?;
    match address {
        Address::Transparent(address @ TransparentAddress::PublicKeyHash(_)) => Ok(address),
        _ => Err(WalletError::TransparentBuild(
            "a P2PKH address is required".into(),
        )),
    }
}

fn token_ticker(ticker: &str, standard: bool) -> Result<(), WalletError> {
    if ticker.is_empty()
        || ticker.len() > 8
        || !ticker.bytes().all(|byte| {
            if standard {
                byte.is_ascii_uppercase()
            } else {
                byte.is_ascii_lowercase() || byte.is_ascii_digit()
            }
        })
    {
        return Err(WalletError::TransparentBuild(
            "invalid CATE-20 ticker".into(),
        ));
    }
    Ok(())
}

fn token_deploy_payload(ticker: &str) -> Result<OpReturnData, WalletError> {
    token_ticker(ticker, true)?;
    let mut payload = [0u8; 14];
    payload[..6].copy_from_slice(b"CAT2\x03\x01");
    payload[6..6 + ticker.len()].copy_from_slice(ticker.as_bytes());
    OpReturnData::new(payload.to_vec()).map_err(|e| WalletError::TransparentBuild(e.to_string()))
}

fn typed_devnet_deploy_payload(ticker: &str) -> Result<OpReturnData, WalletError> {
    token_ticker(ticker, true)?;
    OpReturnData::typed_devnet(format!("CATE:1:D:CAT2:D:{ticker}").into_bytes())
        .map_err(|e| WalletError::TransparentBuild(e.to_string()))
}

fn typed_devnet_transfer_payload(
    ticker: &str,
    amount: &str,
    nonce: &str,
    recipient_hash: [u8; 20],
) -> Result<OpReturnData, WalletError> {
    token_ticker(ticker, true)?;
    const FIXED_SUPPLY: u128 = 42_000_000_000 * 100_000_000;
    let amount_value = amount
        .parse::<u128>()
        .map_err(|_| WalletError::TransparentBuild("invalid CATE-20 amount".into()))?;
    if amount_value == 0 || amount_value > FIXED_SUPPLY || amount != amount_value.to_string() {
        return Err(WalletError::TransparentBuild(
            "noncanonical CATE-20 amount".into(),
        ));
    }
    let nonce_value = nonce
        .parse::<u64>()
        .map_err(|_| WalletError::TransparentBuild("invalid CATE-20 nonce".into()))?;
    if nonce != nonce_value.to_string() {
        return Err(WalletError::TransparentBuild(
            "noncanonical CATE-20 nonce".into(),
        ));
    }
    let payload = format!(
        "CATE:1:D:CAT2:T:{ticker}:{amount}:{nonce}:{}",
        hex::encode_upper(recipient_hash)
    );
    OpReturnData::typed_devnet(payload.into_bytes())
        .map_err(|e| WalletError::TransparentBuild(e.to_string()))
}

fn token_deploy_payload_for_chain(
    chain_type: crate::config::ChainType,
    ticker: &str,
) -> Result<OpReturnData, WalletError> {
    if chain_type == crate::config::ChainType::CatecashDevnet {
        typed_devnet_deploy_payload(ticker)
    } else {
        token_deploy_payload(ticker)
    }
}

fn token_transfer_payload_for_chain(
    chain_type: crate::config::ChainType,
    ticker: &str,
    amount: &str,
    nonce: &str,
    recipient_hash: [u8; 20],
) -> Result<OpReturnData, WalletError> {
    if chain_type == crate::config::ChainType::CatecashDevnet {
        typed_devnet_transfer_payload(ticker, amount, nonce, recipient_hash)
    } else {
        token_transfer_payload(ticker, amount, nonce, recipient_hash)
    }
}

fn token_transfer_payload(
    ticker: &str,
    amount: &str,
    nonce: &str,
    recipient_hash: [u8; 20],
) -> Result<OpReturnData, WalletError> {
    let standard = ticker.bytes().any(|byte| byte.is_ascii_uppercase());
    token_ticker(ticker, standard)?;
    let amount = amount
        .parse::<u128>()
        .map_err(|_| WalletError::TransparentBuild("invalid CATE-20 amount".into()))?;
    if amount == 0 {
        return Err(WalletError::TransparentBuild(
            "CATE-20 amount must be positive".into(),
        ));
    }
    let nonce = nonce
        .parse::<u64>()
        .map_err(|_| WalletError::TransparentBuild("invalid CATE-20 nonce".into()))?;
    let mut payload = [0u8; 58];
    payload[..6].copy_from_slice(if standard {
        b"CAT2\x03\x03"
    } else {
        b"CAT2\x01\x03"
    });
    payload[6..6 + ticker.len()].copy_from_slice(ticker.as_bytes());
    payload[14..30].copy_from_slice(&amount.to_be_bytes());
    payload[30..38].copy_from_slice(&nonce.to_be_bytes());
    payload[38..].copy_from_slice(&recipient_hash);
    OpReturnData::new(payload.to_vec()).map_err(|e| WalletError::TransparentBuild(e.to_string()))
}

impl LightWallet {
    fn dex_secret_key(
        &self,
        address_id: TransparentAddressId,
    ) -> Result<secp256k1::SecretKey, WalletError> {
        let spending = self.unified_spending_key(address_id.account_id())?;
        let derived = spending
            .transparent()
            .derive_secret_key(
                TransparentKeyScope::from(address_id.scope()),
                address_id.address_index(),
            )
            .map_err(|error| {
                WalletError::TransparentBuild(format!("transparent key derivation: {error}"))
            })?;
        secp256k1::SecretKey::from_secret_bytes(derived.to_secret_bytes()).map_err(|error| {
            WalletError::TransparentBuild(format!("transparent key conversion: {error}"))
        })
    }

    pub fn dex_public_key(&self, encoded_source: &str) -> Result<Vec<u8>, WalletError> {
        dex_intent_tag(self.chain_type)?;
        let source = p2pkh_address(self.chain_type.network_type(), encoded_source)?;
        let address_id = self.is_transparent_wallet_address(&source).ok_or_else(|| {
            WalletError::TransparentBuild("DEX address is outside this wallet".into())
        })?;
        Ok(
            secp256k1::PublicKey::from_secret_key(&self.dex_secret_key(address_id)?)
                .serialize()
                .to_vec(),
        )
    }

    pub fn build_dex_buyer_funding(
        &mut self,
        encoded_source: &str,
        buyer_pubkey: &[u8],
        buyer_zat: u64,
        fee_zat: u64,
    ) -> Result<TxId, WalletError> {
        let tag = dex_intent_tag(self.chain_type)?;
        let source = p2pkh_address(self.chain_type.network_type(), encoded_source)?;
        let address_id = self.is_transparent_wallet_address(&source).ok_or_else(|| {
            WalletError::TransparentBuild("funding source is outside this wallet".into())
        })?;
        let target_height = self
            .get_migration_heights()?
            .ok_or(WalletError::NoSyncData)?
            .0;
        let minimum = buyer_zat
            .checked_add(fee_zat)
            .and_then(|value| value.checked_add(1_000))
            .ok_or_else(|| WalletError::TransparentBuild("buyer funding overflow".into()))?;
        let coin = self
            .spendable_transparent_coins(target_height, false, false)
            .into_iter()
            .filter(|coin| coin.address() == encoded_source && coin.value() >= minimum)
            .min_by_key(|coin| coin.value())
            .ok_or_else(|| {
                WalletError::TransparentBuild("confirmed seller funding unavailable".into())
            })?;
        let secret = self.dex_secret_key(address_id)?;
        let pubkey = secp256k1::PublicKey::from_secret_key(&secret).serialize();
        let raw = catecash_standing_sale_writer::fund_buyer_for_network(
            tag,
            dex_coin(coin, &pubkey),
            &secret,
            buyer_pubkey,
            buyer_zat,
            fee_zat,
            u32::from(target_height),
        )
        .map_err(WalletError::TransparentBuild)?;
        self.record_transparent_transaction(&raw, target_height)
    }

    pub fn build_dex_intent(
        &mut self,
        encoded_source: &str,
        ticker: &str,
        amount: &str,
        nonce: &str,
        price_catemoto: &str,
        expiry_height: u32,
        anchor_zat: u64,
    ) -> Result<TxId, WalletError> {
        let (preview, target_height) = self.dex_intent_raw(
            encoded_source,
            ticker,
            amount,
            nonce,
            price_catemoto,
            expiry_height,
            anchor_zat,
        )?;
        self.record_transparent_transaction(&preview.raw, target_height)
    }

    pub fn build_dex_intent_raw(
        &self,
        encoded_source: &str,
        ticker: &str,
        amount: &str,
        nonce: &str,
        price_catemoto: &str,
        expiry_height: u32,
        anchor_zat: u64,
    ) -> Result<String, WalletError> {
        let preview = self.preview_dex_intent(
            encoded_source,
            ticker,
            amount,
            nonce,
            price_catemoto,
            expiry_height,
            anchor_zat,
        )?;
        Ok(hex::encode(preview.raw))
    }

    pub fn preview_dex_intent(
        &self,
        encoded_source: &str,
        ticker: &str,
        amount: &str,
        nonce: &str,
        price_catemoto: &str,
        expiry_height: u32,
        anchor_zat: u64,
    ) -> Result<DexIntentPreview, WalletError> {
        self.dex_intent_raw(
            encoded_source,
            ticker,
            amount,
            nonce,
            price_catemoto,
            expiry_height,
            anchor_zat,
        )
        .map(|(preview, _)| preview)
    }

    fn intent_context(
        &self,
        encoded_source: &str,
        ticker: &str,
        amount: &str,
        nonce: &str,
        price_catemoto: &str,
        expiry_height: u32,
    ) -> Result<IntentContext, WalletError> {
        let tag = dex_intent_tag(self.chain_type)?;
        let record = catecash_standing_sale_writer::encode_intent_record_for_network(
            tag,
            ticker,
            amount,
            nonce,
            price_catemoto,
            expiry_height,
        )
        .map_err(|_| DexSigningError::InvalidTerms)?;
        let source = p2pkh_address(self.chain_type.network_type(), encoded_source)
            .map_err(|_| DexSigningError::InvalidTerms)?;
        let address_id = self
            .is_transparent_wallet_address(&source)
            .ok_or(DexSigningError::InvalidTerms)?;
        let target_height = self
            .get_migration_heights()?
            .ok_or(WalletError::NoSyncData)?
            .0;
        let tip_height = u32::from(target_height).saturating_sub(1);
        if tip_height == 0 {
            return Err(DexSigningError::StaleChain.into());
        }
        if expiry_height <= tip_height {
            return Err(DexSigningError::IntentExpired.into());
        }
        let fee_zat = self
            .dex_intent_fee(&source, &record, target_height)?
            .into_u64();
        Ok(IntentContext {
            record,
            source,
            address_id,
            target_height,
            fee_zat,
        })
    }

    fn intent_coins<'a>(
        &'a self,
        encoded_source: &'a str,
        target_height: BlockHeight,
    ) -> impl Iterator<Item = &'a TransparentCoin> {
        self.spendable_transparent_coins(target_height, false, false)
            .into_iter()
            .filter(move |coin| coin.address() == encoded_source)
            .filter(move |coin| {
                self.output_transaction(*coin)
                    .transaction()
                    .transparent_bundle()
                    .is_some_and(|bundle| !bundle.is_coinbase())
            })
            .filter(move |coin| {
                self.output_transaction(*coin)
                    .status()
                    .get_confirmed_height()
                    .is_some_and(|height| {
                        u32::from(target_height).saturating_sub(u32::from(height)) >= 10
                    })
            })
    }

    /// Check the original outpoint against the current spendable set and fee rule.
    pub fn validate_dex_intent(
        &self,
        encoded_source: &str,
        ticker: &str,
        amount: &str,
        nonce: &str,
        price_catemoto: &str,
        expiry_height: u32,
        relay_tip: u32,
        reviewed: &DexIntentPreview,
    ) -> Result<IntentValidation, WalletError> {
        let context = self.intent_context(
            encoded_source,
            ticker,
            amount,
            nonce,
            price_catemoto,
            expiry_height,
        )?;
        let funding = &reviewed.funding;
        let tx_expiry = verify_signed_dex_intent(
            &reviewed.raw,
            &context.record,
            &context.source,
            reviewed.anchor_zat,
            funding,
            reviewed.fee_zat,
            reviewed.change_zat,
        )?;
        if relay_tip >= expiry_height {
            return Err(DexSigningError::IntentExpired.into());
        }
        if relay_tip >= u32::from(tx_expiry) || context.target_height > tx_expiry {
            return Ok(IntentValidation::TransactionExpired);
        }
        if reviewed.change_zat > 0 && reviewed.change_zat < 1_000 {
            return Err(DexSigningError::InvalidTerms.into());
        }
        if context.fee_zat != reviewed.fee_zat {
            return Ok(IntentValidation::FeeChanged);
        }
        let expected = OutPoint::new(funding.txid, funding.vout);
        if !self
            .intent_coins(encoded_source, context.target_height)
            .any(|coin| {
                OutPoint::from(coin.output_id()) == expected && coin.value() == funding.value_zat
            })
        {
            return Ok(IntentValidation::InputUnavailable);
        }
        Ok(IntentValidation::Valid)
    }

    fn dex_intent_raw(
        &self,
        encoded_source: &str,
        ticker: &str,
        amount: &str,
        nonce: &str,
        price_catemoto: &str,
        expiry_height: u32,
        anchor_zat: u64,
    ) -> Result<(DexIntentPreview, BlockHeight), WalletError> {
        let IntentContext {
            record,
            source,
            address_id,
            target_height,
            fee_zat,
        } = self.intent_context(
            encoded_source,
            ticker,
            amount,
            nonce,
            price_catemoto,
            expiry_height,
        )?;
        let tip_height = u32::from(target_height).saturating_sub(1);
        let required = intent_required(anchor_zat, fee_zat)?;
        let coin = self
            .intent_coins(encoded_source, target_height)
            .filter(|coin| matches!(coin.value().checked_sub(required), Some(0 | 1_000..)))
            .min_by_key(|coin| coin.value())
            .ok_or_else(|| WalletError::Dex(DexSigningError::InsufficientFunds))?;
        let secret = self.dex_secret_key(address_id)?;
        let pubkey = secp256k1::PublicKey::from_secret_key(&secret);
        let source_coin = dex_coin(coin, &pubkey.serialize());
        let raw = catecash_standing_sale_writer::build_intent_for_network(
            dex_intent_tag(self.chain_type)?,
            source_coin.clone(),
            &secret,
            record.clone(),
            tip_height,
            anchor_zat,
            fee_zat,
        )
        .map_err(WalletError::TransparentBuild)?;
        let change = source_coin
            .value_zat
            .checked_sub(required)
            .ok_or(DexSigningError::InsufficientFunds)?;
        verify_signed_dex_intent(
            &raw,
            &record,
            &source,
            anchor_zat,
            &source_coin,
            fee_zat,
            change,
        )?;
        Ok((
            DexIntentPreview {
                raw,
                fee_zat,
                anchor_zat,
                funding: source_coin,
                change_zat: change,
            },
            target_height,
        ))
    }

    fn verify_dex_acceptance(
        &self,
        accepted: &DexIntentAcceptance,
        current_height: u32,
    ) -> Result<(), WalletError> {
        if accepted.record.len() != INTENT_RECORD_LEN
            || accepted.accepted_height == 0
            || accepted.accepted_height > accepted.scanned_height
            || accepted.scanned_height != current_height
            || accepted.confirmations != accepted.scanned_height - accepted.accepted_height + 1
        {
            return Err(DexSigningError::StaleChain.into());
        }
        if accepted.record[INTENT_NETWORK_TAG_OFFSET] != dex_intent_tag(self.chain_type)? {
            return Err(DexSigningError::InvalidTerms.into());
        }
        let expiry = u32::from_be_bytes(
            accepted.record[47..51]
                .try_into()
                .map_err(|_| WalletError::TransparentBuild("invalid intent expiry".into()))?,
        );
        if current_height >= expiry {
            return Err(DexSigningError::IntentExpired.into());
        }
        let scanned_block = self
            .wallet_blocks
            .get(&BlockHeight::from_u32(accepted.scanned_height))
            .ok_or_else(|| WalletError::Dex(DexSigningError::StaleChain))?;
        if scanned_block.block_hash().to_string() != accepted.scanned_hash {
            return Err(DexSigningError::StaleChain.into());
        }
        Ok(())
    }

    fn confirmed_dex_coin(
        &self,
        coin: &TransparentCoin,
        target_height: BlockHeight,
        script: &zcash_transparent::address::Script,
    ) -> bool {
        let parent = self.output_transaction(coin);
        parent
            .status()
            .get_confirmed_height()
            .is_some_and(|h| h < target_height)
            && parent
                .transaction()
                .transparent_bundle()
                .is_some_and(|outputs| {
                    !outputs.is_coinbase()
                        && outputs
                            .vout
                            .get(coin.output_id().output_index() as usize)
                            .is_some_and(|out| {
                                *out.script_pubkey() == *script
                                    && out.value().into_u64() == coin.value()
                            })
                })
    }

    pub fn sign_dex_offer(
        &self,
        encoded_source: &str,
        accepted: &DexIntentAcceptance,
        reviewed_anchor: u64,
    ) -> Result<SignedIntentOffer, WalletError> {
        dex_intent_tag(self.chain_type)?;
        let source = p2pkh_address(self.chain_type.network_type(), encoded_source)?;
        let TransparentAddress::PublicKeyHash(source_hash) = source else {
            unreachable!()
        };
        if hex::encode(source_hash) != accepted.seller {
            return Err(DexSigningError::InvalidTerms.into());
        }
        let address_id = self
            .is_transparent_wallet_address(&source)
            .ok_or(DexSigningError::InvalidTerms)?;
        let target_height = self
            .get_migration_heights()?
            .ok_or(WalletError::NoSyncData)?
            .0;
        let current_height = u32::from(target_height).saturating_sub(1);
        self.verify_dex_acceptance(accepted, current_height)?;
        let intent = self
            .wallet_transactions
            .get(&accepted.txid)
            .ok_or(DexSigningError::IntentMissing)?;
        if intent.status().get_confirmed_height().map(u32::from) != Some(accepted.accepted_height) {
            return Err(DexSigningError::StaleChain.into());
        }
        let bundle = intent.transaction().transparent_bundle().ok_or_else(|| {
            WalletError::TransparentBuild("intent has no transparent bundle".into())
        })?;
        let script: zcash_transparent::address::Script = source.script().into();
        if bundle.vout.len() < 2
            || null_data_payload(bundle.vout[0].script_pubkey().0.0.as_slice())
                != Some(accepted.record.clone())
            || *bundle.vout[1].script_pubkey() != script
        {
            return Err(WalletError::TransparentBuild(
                "accepted intent transaction differs from wallet".into(),
            ));
        }
        let coins = self.spendable_transparent_coins(target_height, false, false);
        let anchor = coins
            .iter()
            .copied()
            .find(|coin| {
                coin.output_id().txid() == accepted.txid && coin.output_id().output_index() == 1
            })
            .ok_or_else(|| WalletError::Dex(DexSigningError::SpentInput))?;
        if anchor.address() != encoded_source
            || reviewed_anchor < 1_000
            || anchor.value() != reviewed_anchor
            || bundle.vout[1].value().into_u64() != reviewed_anchor
        {
            return Err(DexSigningError::InvalidTerms.into());
        }
        let second = coins
            .into_iter()
            .filter(|coin| coin.address() == encoded_source)
            .filter(|coin| coin.output_id() != anchor.output_id())
            .filter(|coin| self.confirmed_dex_coin(coin, target_height, &script))
            .filter(|coin| coin.value() > 0)
            .min_by_key(|coin| coin.value())
            .ok_or_else(|| WalletError::Dex(DexSigningError::SpentInput))?;
        let secret = self.dex_secret_key(address_id)?;
        let pubkey = secp256k1::PublicKey::from_secret_key(&secret).serialize();
        let display_txid: [u8; 32] = hex::decode(accepted.txid.to_string())
            .map_err(|e| WalletError::TransparentBuild(format!("intent txid encoding: {e}")))?
            .try_into()
            .map_err(|_| WalletError::TransparentBuild("intent txid length".into()))?;
        let tag = dex_intent_tag(self.chain_type)?;
        let offer = catecash_standing_sale_writer::seller_sign_intent_fill_for_network(
            tag,
            [dex_coin(anchor, &pubkey), dex_coin(second, &pubkey)],
            &secret,
            accepted.record.clone(),
            display_txid,
        )
        .map_err(WalletError::TransparentBuild)?;
        catecash_standing_sale_writer::verify_intent_offer_for_network(tag, &offer)
            .map_err(DexSigningError::InvalidSignature)?;
        Ok(offer)
    }

    pub fn build_dex_fill(
        &self,
        encoded_source: &str,
        accepted: &DexIntentAcceptance,
        offer: &SignedIntentOffer,
    ) -> Result<DexCompletedFill, WalletError> {
        self.build_dex_fill_with_fee(encoded_source, accepted, offer, None)
    }

    pub fn build_dex_fill_with_fee(
        &self,
        encoded_source: &str,
        accepted: &DexIntentAcceptance,
        offer: &SignedIntentOffer,
        fee_override: Option<u64>,
    ) -> Result<DexCompletedFill, WalletError> {
        let tag = dex_intent_tag(self.chain_type)?;
        catecash_standing_sale_writer::verify_intent_offer_for_network(tag, offer)
            .map_err(DexSigningError::InvalidSignature)?;
        let seller_public = secp256k1::PublicKey::from_slice(&offer.seller[0].pubkey)
            .map_err(|error| DexSigningError::InvalidSignature(error.to_string()))?;
        let TransparentAddress::PublicKeyHash(seller_hash) =
            TransparentAddress::from_pubkey(&seller_public)
        else {
            unreachable!()
        };
        if hex::encode(seller_hash) != accepted.seller {
            return Err(DexSigningError::InvalidTerms.into());
        }
        let display_txid: [u8; 32] = hex::decode(accepted.txid.to_string())
            .map_err(|e| WalletError::TransparentBuild(format!("intent txid encoding: {e}")))?
            .try_into()
            .map_err(|_| WalletError::TransparentBuild("intent txid length".into()))?;
        if offer.intent_txid != display_txid || offer.intent_record != accepted.record {
            return Err(DexSigningError::InvalidTerms.into());
        }
        let source = p2pkh_address(self.chain_type.network_type(), encoded_source)?;
        let TransparentAddress::PublicKeyHash(buyer_hash) = source else {
            unreachable!()
        };
        if buyer_hash == seller_hash {
            return Err(DexSigningError::InvalidTerms.into());
        }
        let address_id = self
            .is_transparent_wallet_address(&source)
            .ok_or(DexSigningError::InvalidTerms)?;
        let target_height = self
            .get_migration_heights()?
            .ok_or(WalletError::NoSyncData)?
            .0;
        let current_height = u32::from(target_height).saturating_sub(1);
        self.verify_dex_acceptance(accepted, current_height)?;
        let price = offer
            .payout_zat
            .checked_sub(offer.seller[0].value_zat)
            .and_then(|amount| amount.checked_sub(offer.seller[1].value_zat))
            .ok_or(DexSigningError::InvalidTerms)?;
        let automatic_fee = self
            .dex_fill_fee(&source, &offer.fill_record, target_height)?
            .into_u64();
        let fee = match fee_override {
            Some(fee) if fee < automatic_fee => return Err(DexSigningError::InvalidTerms.into()),
            Some(fee) => fee,
            None => automatic_fee,
        };
        let minimum = price
            .checked_add(fee)
            .ok_or_else(|| WalletError::TransparentBuild("buyer funding amount overflow".into()))?;
        let script = source.script().into();
        let coin = self
            .spendable_transparent_coins(target_height, false, false)
            .into_iter()
            .filter(|coin| coin.address() == encoded_source)
            .filter(|coin| self.confirmed_dex_coin(coin, target_height, &script))
            .filter(|coin| coin.value() == minimum || coin.value() >= minimum.saturating_add(1_000))
            .min_by_key(|coin| coin.value())
            .ok_or_else(|| WalletError::Dex(DexSigningError::InsufficientFunds))?;
        let secret = self.dex_secret_key(address_id)?;
        let pubkey = secp256k1::PublicKey::from_secret_key(&secret).serialize();
        let buyer = dex_coin(coin, &pubkey);
        let raw = catecash_standing_sale_writer::buyer_fill_intent_for_network(
            tag,
            offer,
            buyer.clone(),
            &secret,
            fee,
        )
        .map_err(WalletError::TransparentBuild)?;
        catecash_standing_sale_writer::verify_intent_fill_for_network(tag, offer, &buyer, &raw)
            .map_err(WalletError::TransparentBuild)?;
        let branch = dex_intent_branch(dex_intent_tag(self.chain_type)?)?;
        let transaction =
            Transaction::read(raw.as_slice(), branch).map_err(|_| DexSigningError::InvalidTerms)?;
        if transaction.consensus_branch_id() != branch {
            return Err(DexSigningError::InvalidTerms.into());
        }
        let outputs = &transaction
            .transparent_bundle()
            .ok_or(DexSigningError::InvalidTerms)?
            .vout;
        let change = outputs.get(2).map_or(0, |output| output.value().into_u64());
        if buyer.value_zat.checked_sub(change) != Some(minimum) {
            return Err(DexSigningError::InvalidTerms.into());
        }
        Ok(DexCompletedFill {
            txid: transaction.txid().to_string(),
            fee_catemoto: fee.to_string(),
            required_catemoto: minimum.to_string(),
            change_catemoto: change.to_string(),
            buyer,
            raw_hex: hex::encode(raw),
        })
    }

    fn dex_fill_fee(
        &self,
        buyer: &TransparentAddress,
        record: &[u8],
        target_height: BlockHeight,
    ) -> Result<Zatoshis, WalletError> {
        use zcash_transparent::builder::TransparentBuilder;

        let mut outputs = TransparentBuilder::empty();
        let dust = Zatoshis::from_u64(1_000)?;
        outputs
            .add_output(buyer, dust)
            .map_err(|e| WalletError::TransparentBuild(format!("seller payout estimate: {e:?}")))?;
        outputs
            .add_null_data_output(record)
            .map_err(|e| WalletError::TransparentBuild(format!("fill record estimate: {e:?}")))?;
        outputs
            .add_output(buyer, dust)
            .map_err(|e| WalletError::TransparentBuild(format!("buyer change estimate: {e:?}")))?;
        self.transparent_fee(&outputs, 3, target_height)
    }

    fn dex_intent_fee(
        &self,
        source: &TransparentAddress,
        record: &[u8],
        target_height: BlockHeight,
    ) -> Result<Zatoshis, WalletError> {
        use zcash_transparent::builder::TransparentBuilder;

        let mut outputs = TransparentBuilder::empty();
        outputs
            .add_null_data_output(record)
            .map_err(|e| WalletError::TransparentBuild(format!("intent record: {e:?}")))?;
        let dust = Zatoshis::from_u64(1_000)?;
        outputs
            .add_output(source, dust)
            .map_err(|e| WalletError::TransparentBuild(format!("intent anchor: {e:?}")))?;
        outputs
            .add_output(source, dust)
            .map_err(|e| WalletError::TransparentBuild(format!("intent change: {e:?}")))?;
        self.transparent_fee(&outputs, 1, target_height)
    }

    pub fn build_token_deploy(&mut self, source: &str, ticker: &str) -> Result<TxId, WalletError> {
        let data = token_deploy_payload_for_chain(self.chain_type, ticker)?;
        self.build_token_record(source, &data)
    }
    /// Encodes a Devnet CATE-20 transfer and spends CATE from the token source address.
    pub fn build_token_transfer(
        &mut self,
        source: &str,
        ticker: &str,
        amount: &str,
        nonce: &str,
        recipient: &str,
    ) -> Result<TxId, WalletError> {
        if source == recipient {
            return Err(WalletError::TransparentBuild(
                "CATE-20 cannot transfer to its source address".into(),
            ));
        }
        let TransparentAddress::PublicKeyHash(hash) =
            p2pkh_address(self.chain_type.network_type(), recipient)?
        else {
            unreachable!()
        };
        let data = token_transfer_payload_for_chain(self.chain_type, ticker, amount, nonce, hash)?;
        self.build_token_record(source, &data)
    }

    /// Builds a CATE-20 record using one confirmed wallet coin and returns the remainder to its source address.
    fn build_token_record(
        &mut self,
        encoded_source: &str,
        data: &OpReturnData,
    ) -> Result<TxId, WalletError> {
        if !matches!(
            self.chain_type,
            crate::config::ChainType::CatecashDevnet
                | crate::config::ChainType::CatecashTestnet
                | crate::config::ChainType::CatecashMainnet
        ) {
            return Err(WalletError::TransparentBuild(
                "CATE-20 sends require a Catecash network".into(),
            ));
        }
        let source = p2pkh_address(self.chain_type.network_type(), encoded_source)?;
        let address_id = self.is_transparent_wallet_address(&source).ok_or_else(|| {
            WalletError::TransparentBuild("token source address is outside this wallet".into())
        })?;
        let target_height = self
            .get_migration_heights()?
            .ok_or(WalletError::NoSyncData)?
            .0;
        let fee = self.op_return_send_fee(&source, data, target_height)?;
        let fee_u64 = fee.into_u64();
        let coin = self
            .spendable_transparent_coins(target_height, false, false)
            .into_iter()
            .filter(|coin| coin.address() == encoded_source)
            .filter(|coin| {
                self.output_transaction(*coin)
                    .transaction()
                    .transparent_bundle()
                    .is_some_and(|bundle| !bundle.is_coinbase())
            })
            .filter(|coin| {
                self.output_transaction(*coin)
                    .status()
                    .get_confirmed_height()
                    .is_some_and(|height| {
                        u32::from(target_height).saturating_sub(u32::from(height)) >= 10
                    })
            })
            .filter(|coin| coin.value() >= fee_u64 + 1_000)
            .min_by_key(|coin| coin.value())
            .ok_or_else(|| {
                WalletError::TransparentBuild(
                    "a confirmed non-coinbase CATE output is needed for the token fee".into(),
                )
            })?;
        let amount = Zatoshis::from_u64(coin.value() - fee_u64)?;
        let outpoint = coin.output_id().into();
        let txout = TxOut::new(Zatoshis::from_u64(coin.value())?, coin.script().clone());
        self.build_op_return_send(
            address_id.account_id(),
            address_id,
            outpoint,
            txout,
            &source,
            amount,
            data,
            target_height,
        )
    }

    pub fn catecash_swap_key(&self, encoded_address: &str) -> Result<[u8; 32], WalletError> {
        if self.chain_type != crate::config::ChainType::CatecashMainnet {
            return Err(WalletError::TransparentBuild(
                "Catecash swaps require Mainnet".into(),
            ));
        }
        let address = crate::wallet::keys::transparent_address_from_encoded(
            self.chain_type.network_type(),
            encoded_address,
        )
        .map_err(|e| WalletError::TransparentBuild(e.to_string()))?;
        let id = self
            .is_transparent_wallet_address(&address)
            .ok_or_else(|| {
                WalletError::TransparentBuild("swap address is outside this wallet".into())
            })?;
        let spending = self.unified_spending_key(id.account_id())?;
        let secret = spending
            .transparent()
            .derive_secret_key(TransparentKeyScope::from(id.scope()), id.address_index())
            .map_err(|e| WalletError::TransparentBuild(e.to_string()))?;
        Ok(secret.to_secret_bytes())
    }

    fn unified_spending_key(
        &self,
        account_id: zip32::AccountId,
    ) -> Result<UnifiedSpendingKey, WalletError> {
        Ok(self
            .unified_key_store
            .get(&account_id)
            .ok_or(KeyError::NoAccountKeys)?
            .try_into()?)
    }

    /// The ZIP-317 fee for the OP_RETURN send. The transaction has one
    /// P2PKH input, one output to `recipient`, and one null-data output
    /// carrying `data`.
    ///
    /// The upstream fee rule sizes the transaction from its input and
    /// output sizes. No keys are needed. A watch-only wallet can size the
    /// fee.
    pub(crate) fn op_return_send_fee(
        &self,
        recipient: &TransparentAddress,
        data: &OpReturnData,
        target_height: BlockHeight,
    ) -> Result<Zatoshis, WalletError> {
        use zcash_transparent::builder::TransparentBuilder;

        let mut outputs = TransparentBuilder::empty();
        outputs.add_output(recipient, Zatoshis::ZERO).map_err(|e| {
            WalletError::TransparentBuild(format!("fee estimate recipient output: {e:?}"))
        })?;
        outputs
            .add_null_data_output_with_limit(
                data.as_bytes(),
                data.payload_limit_for(self.chain_type)?,
            )
            .map_err(|e| WalletError::TransparentBuild(format!("fee estimate op_return: {e:?}")))?;

        self.transparent_fee(&outputs, 1, target_height)
    }

    fn transparent_fee(
        &self,
        outputs: &zcash_transparent::builder::TransparentBuilder,
        input_count: usize,
        target_height: BlockHeight,
    ) -> Result<Zatoshis, WalletError> {
        use zcash_primitives::transaction::fees::FeeRule as _;
        use zcash_primitives::transaction::fees::transparent::{InputSize, OutputView as _};

        self.effective_fee_rule()
            .fee_required(
                &self.chain_type,
                target_height,
                std::iter::repeat_n(InputSize::STANDARD_P2PKH, input_count),
                outputs.outputs().iter().map(|out| out.serialized_size()),
                0,
                0,
                0,
                0,
            )
            .map_err(|e| WalletError::TransparentBuild(format!("fee estimate: {e:?}")))
    }

    /// Builds and records the OP_RETURN send. The transaction spends
    /// `source_outpoint` to pay `amount` to `recipient` and carries `data`
    /// in a null-data output. The input value must equal `amount` plus the
    /// fee from [`Self::op_return_send_fee`]. The transaction has no change
    /// output. The builder rejects any other input value.
    ///
    /// Returns the txid. The transaction is recorded with `Calculated`
    /// status for `transmit_transactions`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_op_return_send(
        &mut self,
        account_id: zip32::AccountId,
        source_address_id: TransparentAddressId,
        source_outpoint: OutPoint,
        source_txout: TxOut,
        recipient: &TransparentAddress,
        amount: Zatoshis,
        data: &OpReturnData,
        target_height: BlockHeight,
    ) -> Result<TxId, WalletError> {
        let raw_tx = self.build_op_return_send_raw(
            account_id,
            source_address_id,
            source_outpoint,
            source_txout,
            recipient,
            amount,
            data,
            target_height,
        )?;
        self.record_transparent_transaction(&raw_tx, target_height)
    }

    /// Builds and signs the OP_RETURN send without recording it. Returns
    /// the raw transaction bytes. [`Self::build_op_return_send`] adds
    /// persistence.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_op_return_send_raw(
        &self,
        account_id: zip32::AccountId,
        source_address_id: TransparentAddressId,
        source_outpoint: OutPoint,
        source_txout: TxOut,
        recipient: &TransparentAddress,
        amount: Zatoshis,
        data: &OpReturnData,
        target_height: BlockHeight,
    ) -> Result<Vec<u8>, WalletError> {
        let usk = self.unified_spending_key(account_id)?;
        let secret_key = usk
            .transparent()
            .derive_secret_key(
                TransparentKeyScope::from(source_address_id.scope()),
                source_address_id.address_index(),
            )
            .map_err(|e| {
                WalletError::TransparentBuild(format!("transparent key derivation: {e}"))
            })?;
        let mut signing_set = TransparentSigningSet::new();
        let pubkey = signing_set.add_key(secret_key);

        let mut builder = Builder::new(
            self.chain_type,
            target_height,
            transparent_only_build_config(),
        )
        .with_expiry_height(crate::wallet::expiry::tx_expiry_height(
            &self.chain_type,
            target_height,
        ));
        builder
            .add_transparent_p2pkh_input(pubkey, source_outpoint, source_txout)
            .map_err(|e| WalletError::TransparentBuild(format!("input: {e:?}")))?;
        builder
            .add_transparent_output(recipient, amount)
            .map_err(|e| WalletError::TransparentBuild(format!("recipient output: {e:?}")))?;
        builder
            .add_transparent_null_data_output_with_limit::<std::convert::Infallible>(
                data.as_bytes(),
                data.payload_limit_for(self.chain_type)?,
            )
            .map_err(|e| WalletError::TransparentBuild(format!("op_return: {e:?}")))?;

        let prover = utils::LazySaplingProver::default();
        let build_result = builder
            .build(
                &signing_set,
                &[],
                &[],
                crate::utils::system_rng(),
                &prover,
                &prover,
                &self.effective_fee_rule(),
            )
            .map_err(|e| WalletError::TransparentBuild(format!("build: {e:?}")))?;

        let mut raw_tx = Vec::new();
        build_result
            .transaction()
            .write(&mut raw_tx)
            .map_err(WalletError::TransactionWrite)?;
        Ok(raw_tx)
    }

    /// Finds the transparent output that pays `address` in the wallet
    /// transaction `txid`. Returns the outpoint and the coin.
    pub(crate) fn find_transparent_output(
        &self,
        txid: TxId,
        address: &TransparentAddress,
    ) -> Result<(OutPoint, TxOut), WalletError> {
        let wallet_transaction = self
            .wallet_transactions
            .get(&txid)
            .ok_or(WalletError::TransactionNotFound(txid))?;
        let bundle = wallet_transaction
            .transaction()
            .transparent_bundle()
            .ok_or(WalletError::DeshieldOutputNotFound)?;
        let script: zcash_transparent::address::Script = address.script().into();
        let (index, txout) = bundle
            .vout
            .iter()
            .enumerate()
            .find(|(_, out)| *out.script_pubkey() == script)
            .ok_or(WalletError::DeshieldOutputNotFound)?;
        Ok((OutPoint::new(txid.into(), index as u32), txout.clone()))
    }

    /// Records a calculated transparent transaction in the wallet. Marks
    /// the spent coins and stores the transaction with `Calculated` status
    /// for `transmit_transactions`. This is the same procedure
    /// [`crate::wallet::migration`] uses for its calculated transactions.
    fn record_transparent_transaction(
        &mut self,
        raw_tx: &[u8],
        target_height: BlockHeight,
    ) -> Result<TxId, WalletError> {
        let transaction = Transaction::read(
            raw_tx,
            BranchId::for_height(&self.chain_type, target_height),
        )
        .map_err(WalletError::TransactionRead)?;
        let txid = transaction.txid();

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after unix epoch")
            .as_secs() as u32;
        let chain_type = self.chain_type;
        let ufvks = pepper_sync::wallet::traits::SyncWallet::get_unified_full_viewing_keys(self)?;
        match pepper_sync::scan_pending_transaction(
            &chain_type,
            &ufvks,
            self,
            transaction,
            zl_common::status::ConfirmationStatus::Calculated(target_height),
            timestamp,
        ) {
            Ok(()) => (),
            Err(pepper_sync::error::SyncError::ScanError(e)) => return Err(e.into()),
            Err(pepper_sync::error::SyncError::WalletError(e)) => return Err(e),
            Err(_) => {
                panic!("`scan_pending_transaction` should only return scan or wallet errors")
            }
        }
        self.save_required = true;

        Ok(txid)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use zcash_protocol::value::Zatoshis;
    use zcash_transparent::address::TransparentAddress;
    use zcash_transparent::bundle::{OutPoint, TxOut};

    use super::*;
    use crate::testutils::synthetic_wallet::SyntheticWalletBuilder;
    use crate::wallet::LightWallet;

    const PREVIEW_TIP_HEIGHT: u32 = 50;
    const PREVIEW_EXPIRY_HEIGHT: u32 = 100;
    const PREVIEW_ANCHOR_ZAT: u64 = 2_000;
    const PREVIEW_FEE_ZAT: u64 = 5_000;
    const PREVIEW_FUNDING_ZAT: u64 = 100_000;

    #[test]
    fn dex_intent_network_tags_bind_relay_terms_to_the_wallet_chain() {
        use crate::config::ChainType;

        assert!(matches!(
            dex_intent_tag(ChainType::CatecashDevnet),
            Ok(DEVNET_INTENT_TAG)
        ));
        assert!(matches!(
            dex_intent_tag(ChainType::CatecashTestnet),
            Ok(TESTNET_INTENT_TAG)
        ));
        assert!(matches!(
            dex_intent_tag(ChainType::CatecashMainnet),
            Ok(MAINNET_INTENT_TAG)
        ));
        assert!(matches!(
            dex_intent_tag_for_name("mainnet"),
            Ok(MAINNET_INTENT_TAG)
        ));
        assert!(matches!(
            dex_intent_branch(MAINNET_INTENT_TAG),
            Ok(BranchId::CatecashMainnet)
        ));
        assert!(dex_intent_tag_for_name("zcash-mainnet").is_err());
        let txid = "ab".repeat(32);
        let seller = "cd".repeat(20);
        let hash = "ef".repeat(32);
        for (network, tag) in [
            ("devnet", DEVNET_INTENT_TAG),
            ("testnet", TESTNET_INTENT_TAG),
            ("mainnet", MAINNET_INTENT_TAG),
        ] {
            let accepted = DexIntentAcceptance::from_relay_for_network(
                network,
                &txid,
                &seller,
                "CAT",
                "1",
                "2",
                "3000",
                PREVIEW_EXPIRY_HEIGHT,
                51,
                60,
                &hash,
                10,
            )
            .expect("the fixed Catecash relay fields form a valid intent");
            assert_eq!(
                &accepted.record[..INTENT_RECORD_PREFIX.len()],
                INTENT_RECORD_PREFIX
            );
            assert_eq!(accepted.record[INTENT_NETWORK_TAG_OFFSET], tag);
        }
    }

    struct PreviewFixture {
        raw: Vec<u8>,
        record: Vec<u8>,
        seller: TransparentAddress,
        anchor: u64,
        funding: DexCoin,
        change: u64,
    }

    impl PreviewFixture {
        fn new(funding_zat: u64) -> Self {
            let secret = Self::secret();
            let pubkey = secp256k1::PublicKey::from_secret_key(&secret);
            let seller = TransparentAddress::from_pubkey(&pubkey);
            let funding = DexCoin {
                txid: [7; 32],
                vout: 0,
                value_zat: funding_zat,
                pubkey: pubkey.serialize().to_vec(),
                script_sig: Vec::new(),
            };
            let record = catecash_standing_sale_writer::encode_intent_record(
                "CAT",
                "1",
                "2",
                "3000",
                PREVIEW_EXPIRY_HEIGHT,
            )
            .expect("the fixture terms encode");
            let raw = Self::sign(&funding, &record, PREVIEW_ANCHOR_ZAT);
            Self {
                raw,
                record,
                seller,
                anchor: PREVIEW_ANCHOR_ZAT,
                funding,
                change: funding_zat - PREVIEW_ANCHOR_ZAT - PREVIEW_FEE_ZAT,
            }
        }

        fn secret() -> secp256k1::SecretKey {
            secp256k1::SecretKey::from_secret_bytes([4; 32]).expect("the fixture scalar is valid")
        }

        fn sign(funding: &DexCoin, record: &[u8], anchor: u64) -> Vec<u8> {
            build_intent(
                funding.clone(),
                &Self::secret(),
                record.to_vec(),
                PREVIEW_TIP_HEIGHT,
                anchor,
                PREVIEW_FEE_ZAT,
            )
            .expect("the fixture funds the anchor, fee and any change")
        }

        fn verify(&self, raw: &[u8]) -> Result<BlockHeight, WalletError> {
            verify_signed_dex_intent(
                raw,
                &self.record,
                &self.seller,
                self.anchor,
                &self.funding,
                PREVIEW_FEE_ZAT,
                self.change,
            )
        }

        fn assert_mismatch(&self, raw: &[u8], case: &str) {
            assert!(
                Transaction::read(raw, BranchId::Catecash).is_ok()
                    && matches!(
                        self.verify(raw),
                        Err(WalletError::Dex(DexSigningError::InvalidTerms))
                    ),
                "{case} must reach the signed intent comparison and fail"
            );
        }

        fn alter_outputs(&self, edit: impl FnOnce(&mut Vec<TxOut>)) -> Vec<u8> {
            use zcash_primitives::transaction::Authorized;

            let tx = Transaction::read(self.raw.as_slice(), BranchId::Catecash)
                .expect("the signed fixture is a Catecash transaction");
            let altered = tx.into_data().map_bundles::<Authorized>(
                |bundle| {
                    let mut bundle = bundle.expect("the signed fixture spends a transparent input");
                    edit(&mut bundle.vout);
                    Some(bundle)
                },
                std::convert::identity,
                std::convert::identity,
            );
            let mut bytes = Vec::new();
            altered
                .freeze()
                .expect("the altered outputs are serializable")
                .write(&mut bytes)
                .expect("writing to a byte vector succeeds");
            bytes
        }
    }

    #[test]
    fn preview_rejects_each_mismatched_review_term() {
        let fixture = PreviewFixture::new(PREVIEW_FUNDING_ZAT);
        assert!(fixture.verify(&fixture.raw).is_ok());
        let mut wrong_branch = fixture.raw.clone();
        const BRANCH_ID_OFFSET: usize = 8;
        wrong_branch[BRANCH_ID_OFFSET..BRANCH_ID_OFFSET + 4]
            .copy_from_slice(&u32::from(BranchId::CatecashTestnet).to_le_bytes());
        assert!(fixture.verify(&wrong_branch).is_err());
        assert!(dex_intent_txid(&wrong_branch).is_err());
        for (case, ticker, amount, nonce, price, expiry) in [
            ("ticker", "DOG", "1", "2", "3000", PREVIEW_EXPIRY_HEIGHT),
            ("amount", "CAT", "2", "2", "3000", PREVIEW_EXPIRY_HEIGHT),
            ("nonce", "CAT", "1", "3", "3000", PREVIEW_EXPIRY_HEIGHT),
            ("price", "CAT", "1", "2", "3001", PREVIEW_EXPIRY_HEIGHT),
            ("expiry", "CAT", "1", "2", "3000", PREVIEW_EXPIRY_HEIGHT + 1),
        ] {
            let changed = catecash_standing_sale_writer::encode_intent_record(
                ticker, amount, nonce, price, expiry,
            )
            .expect("each alternate term is valid on its own");
            let raw = PreviewFixture::sign(&fixture.funding, &changed, PREVIEW_ANCHOR_ZAT);
            fixture.assert_mismatch(&raw, case);
        }
        assert!(fixture.verify(&[]).is_err());
    }

    #[test]
    fn intent_review_requires_the_matching_catecash_branch() {
        let fixture = PreviewFixture::new(PREVIEW_FUNDING_ZAT);
        for (tag, branch) in [
            (TESTNET_INTENT_TAG, BranchId::CatecashTestnet),
            (MAINNET_INTENT_TAG, BranchId::CatecashMainnet),
        ] {
            let record = catecash_standing_sale_writer::encode_intent_record_for_network(
                tag,
                "CAT",
                "1",
                "2",
                "3000",
                PREVIEW_EXPIRY_HEIGHT,
            )
            .expect("the fixed Catecash intent terms are valid");
            let raw = catecash_standing_sale_writer::build_intent_for_network(
                tag,
                fixture.funding.clone(),
                &PreviewFixture::secret(),
                record.clone(),
                PREVIEW_TIP_HEIGHT,
                fixture.anchor,
                PREVIEW_FEE_ZAT,
            )
            .expect("the fixed Catecash fixture funds the anchor and fee");
            let transaction = Transaction::read(raw.as_slice(), BranchId::Catecash)
                .expect("the fixed Catecash transaction parses");
            assert_eq!(transaction.consensus_branch_id(), branch);
            assert_eq!(
                dex_intent_txid(&raw).expect("the branch and record match"),
                transaction.txid()
            );
            assert!(
                verify_signed_dex_intent(
                    &raw,
                    &record,
                    &fixture.seller,
                    fixture.anchor,
                    &fixture.funding,
                    PREVIEW_FEE_ZAT,
                    fixture.change,
                )
                .is_ok()
            );
            assert!(fixture.verify(&raw).is_err());
        }
    }

    #[test]
    fn preview_rejects_changed_anchor_value_and_recipient() {
        let mut fixture = PreviewFixture::new(PREVIEW_FUNDING_ZAT);
        for anchor in [PREVIEW_ANCHOR_ZAT - 1, PREVIEW_ANCHOR_ZAT + 1] {
            let raw = PreviewFixture::sign(&fixture.funding, &fixture.record, anchor);
            fixture.assert_mismatch(&raw, "signed anchor amount");
        }
        fixture.seller = TransparentAddress::PublicKeyHash([5; 20]);
        fixture.assert_mismatch(&fixture.raw, "reviewed seller");
    }

    #[test]
    fn preview_rejects_tampered_anchor_outputs_with_and_without_change() {
        for funding in [PREVIEW_FUNDING_ZAT, PREVIEW_ANCHOR_ZAT + PREVIEW_FEE_ZAT] {
            let mut fixture = PreviewFixture::new(funding);
            assert!(fixture.verify(&fixture.raw).is_ok());
            assert_eq!(fixture.alter_outputs(|_| {}), fixture.raw);

            fixture.anchor -= 1;
            fixture.assert_mismatch(&fixture.raw, "reviewed anchor amount");
            fixture.anchor = PREVIEW_ANCHOR_ZAT;

            let redirected = fixture.alter_outputs(|outputs| {
                let other = TransparentAddress::PublicKeyHash([5; 20]);
                outputs[1] = TxOut::new(outputs[1].value(), other.script().into());
            });
            fixture.assert_mismatch(&redirected, "wrong anchor recipient");

            let malformed = fixture.alter_outputs(|outputs| {
                let mut script = outputs[1].script_pubkey().clone();
                script.0.0.truncate(4);
                outputs[1] = TxOut::new(outputs[1].value(), script);
            });
            fixture.assert_mismatch(&malformed, "truncated anchor key hash");

            let missing = fixture.alter_outputs(|outputs| {
                outputs.remove(1);
            });
            fixture.assert_mismatch(&missing, "missing anchor");

            let misplaced = fixture.alter_outputs(|outputs| {
                outputs.swap(1, if fixture.change == 0 { 0 } else { 2 });
            });
            fixture.assert_mismatch(&misplaced, "wrong anchor index");
        }
    }

    #[test]
    fn preview_checks_change_amount_destination_and_presence() {
        let fixture = PreviewFixture::new(PREVIEW_FUNDING_ZAT);
        let redirected = fixture.alter_outputs(|outputs| {
            let other = TransparentAddress::PublicKeyHash([5; 20]);
            outputs[2] = TxOut::new(outputs[2].value(), other.script().into());
        });
        fixture.assert_mismatch(&redirected, "change paid to another address");
        let wrong_amount = fixture.alter_outputs(|outputs| {
            let amount = Zatoshis::from_u64(fixture.change - 1)
                .expect("the fixture change exceeds one catemoto");
            outputs[2] = TxOut::new(amount, outputs[2].script_pubkey().clone());
        });
        fixture.assert_mismatch(&wrong_amount, "incorrect change amount");
        let missing = fixture.alter_outputs(|outputs| {
            outputs.remove(2);
        });
        fixture.assert_mismatch(&missing, "missing change");

        let exact = PreviewFixture::new(PREVIEW_ANCHOR_ZAT + PREVIEW_FEE_ZAT);
        assert_eq!(exact.change, 0);
        assert!(exact.verify(&exact.raw).is_ok());
        let extra = exact.alter_outputs(|outputs| {
            outputs.push(TxOut::new(Zatoshis::ZERO, exact.seller.script().into()));
        });
        exact.assert_mismatch(&extra, "unexpected change output");
    }

    #[test]
    fn preview_checks_funding_and_fee_before_returning_signed_bytes() {
        let mut fixture = PreviewFixture::new(PREVIEW_FUNDING_ZAT);
        fixture.change -= 1;
        fixture.assert_mismatch(&fixture.raw, "incorrect reported change");
        fixture.change += 1;
        fixture.funding.value_zat -= 1;
        fixture.assert_mismatch(&fixture.raw, "incorrect funding value");
        fixture.funding.value_zat = PREVIEW_ANCHOR_ZAT + PREVIEW_FEE_ZAT - 1;
        assert!(matches!(
            fixture.verify(&fixture.raw),
            Err(WalletError::Dex(DexSigningError::InsufficientFunds))
        ));
        for (anchor, fee) in [(u64::MAX, 1), (1_000, u64::MAX), (1_000, 0), (999, 1)] {
            assert!(matches!(
                intent_required(anchor, fee),
                Err(DexSigningError::InvalidTerms)
            ));
        }
        assert_eq!(intent_required(u64::MAX - 1, 1).ok(), Some(u64::MAX));
    }

    #[test]
    fn wallet_intent_uses_the_dex_carrier_and_anchor_positions() {
        use pepper_sync::sync::{ScanPriority, ScanRange};
        use pepper_sync::wallet::{SyncState, TransactionRecord, TransparentCoin, WalletBlock};
        use zl_common::engine::{
            TransactionRecordOps as _, TransactionRecordParts, TransparentCoinOps as _,
            WalletBlockOps as _, WalletBlockParts,
        };
        use zl_common::status::ConfirmationStatus;
        use zl_common::wallet::TreeBounds;

        let mut wallet = LightWallet::new(
            crate::config::ChainType::CatecashDevnet,
            crate::config::WalletConfig::MnemonicPhrase {
                mnemonic_phrase: zingo_test_vectors::seeds::HOSPITAL_MUSEUM_SEED.to_string(),
                no_of_accounts: NonZeroU32::new(1).expect("one account is nonzero"),
                birthday: 1,
                wallet_settings: crate::wallet::WalletSettings::default(),
            },
        )
        .expect("the seed constructs a Devnet wallet");
        wallet.sync_state = SyncState::new_for_test(vec![ScanRange::from_parts(
            BlockHeight::from_u32(1)..BlockHeight::from_u32(51),
            ScanPriority::Scanned,
        )]);
        let (address_id, encoded_address) = wallet
            .transparent_addresses()
            .iter()
            .next()
            .map(|(id, address)| (*id, address.clone()))
            .expect("the wallet derives a transparent address");
        let spending = wallet
            .unified_spending_key(address_id.account_id())
            .expect("the account has a spending key");
        let derived = spending
            .transparent()
            .derive_secret_key(
                TransparentKeyScope::from(address_id.scope()),
                address_id.address_index(),
            )
            .expect("the wallet derives its transparent key");
        let secret = secp256k1::SecretKey::from_secret_bytes(derived.to_secret_bytes())
            .expect("the derived scalar is valid");
        let pubkey = secp256k1::PublicKey::from_secret_key(&secret).serialize();
        let sender_secret =
            secp256k1::SecretKey::from_secret_bytes([9; 32]).expect("the fixture scalar is valid");
        let sender_pubkey = secp256k1::PublicKey::from_secret_key(&sender_secret).serialize();
        let source = DexCoin {
            txid: [7; 32],
            vout: 0,
            value_zat: 300_000,
            pubkey: sender_pubkey.to_vec(),
            script_sig: Vec::new(),
        };
        let funding = catecash_standing_sale_writer::fund_buyer(
            source,
            &sender_secret,
            &pubkey,
            200_000,
            5_000,
            20,
        )
        .expect("the fixture funds the wallet");
        let funding_tx = Transaction::read(funding.as_slice(), BranchId::Catecash)
            .expect("the funding transaction parses");
        let funding_txid = funding_tx.txid();
        let output = &funding_tx
            .transparent_bundle()
            .expect("the funding is transparent")
            .vout[0];
        let source_script = output.script_pubkey().clone();
        let coin = TransparentCoin::from_parts(
            pepper_sync::wallet::OutputId::new(funding_txid, 0),
            address_id,
            encoded_address.clone(),
            source_script.clone(),
            output.value(),
        );
        wallet.wallet_transactions.insert(
            funding_txid,
            TransactionRecord::from_parts(TransactionRecordParts {
                txid: funding_txid,
                status: ConfirmationStatus::Confirmed(BlockHeight::from_u32(20)),
                transaction: funding_tx,
                datetime: 0,
                transparent_coins: vec![coin],
                sapling_notes: Vec::new(),
                orchard_notes: Vec::new(),
                ironwood_notes: Vec::new(),
                outgoing_sapling_notes: Vec::new(),
                outgoing_orchard_notes: Vec::new(),
                outgoing_ironwood_notes: Vec::new(),
            }),
        );
        assert!(
            wallet
                .build_dex_intent_raw("outside-wallet", "CAT", "1", "2", "3000", 100, 2_000)
                .is_err()
        );
        assert!(
            wallet
                .build_dex_intent_raw(&encoded_address, "CAT", "1", "2", "3000", 100, 300_000)
                .is_err()
        );
        let long_sale = wallet
            .preview_dex_intent(&encoded_address, "CAT", "1", "2", "3000", 500, 2_000)
            .expect("long sale preview");
        assert_eq!(
            wallet
                .validate_dex_intent(
                    &encoded_address,
                    "CAT",
                    "1",
                    "2",
                    "3000",
                    500,
                    400,
                    &long_sale
                )
                .expect("transaction expires before the sale"),
            IntentValidation::TransactionExpired
        );
        let mut preview = wallet
            .preview_dex_intent(&encoded_address, "CAT", "1", "2", "3000", 100, 2_000)
            .expect("reviewable sale");
        let check = |p: &DexIntentPreview| {
            wallet.validate_dex_intent(&encoded_address, "CAT", "1", "2", "3000", 100, 90, p)
        };
        assert_eq!(
            check(&preview).expect("validation result"),
            IntentValidation::Valid
        );
        assert!(
            wallet
                .validate_dex_intent(&encoded_address, "CAT", "1", "3", "3000", 100, 90, &preview)
                .is_err()
        );
        assert!(
            wallet
                .validate_dex_intent(&encoded_address, "CAT", "1", "2", "3000", 1, 90, &preview)
                .is_err()
        );
        preview.fee_zat += 1;
        preview.funding.value_zat += 1;
        assert_eq!(
            check(&preview).expect("validation result"),
            IntentValidation::FeeChanged
        );
        preview.fee_zat -= 1;
        preview.funding.value_zat -= 1;
        let raw_intent = wallet
            .build_dex_intent_raw(&encoded_address, "CAT", "1", "2", "3000", 100, 2_000)
            .expect("the confirmed fixture coin funds this intent");
        let raw_transaction = Transaction::read(
            hex::decode(raw_intent)
                .expect("the wallet returns hex encoded transaction bytes")
                .as_slice(),
            BranchId::Catecash,
        )
        .expect("the wallet returns a valid Catecash transaction");
        let txid = wallet
            .build_dex_intent(&encoded_address, "CAT", "1", "2", "3000", 100, 2_000)
            .expect("the wallet builds a signed intent");
        assert_eq!(raw_transaction.txid(), txid);
        assert_eq!(dex_intent_txid(&preview.raw).expect("review ID"), txid);
        let mut trailing = preview.raw.clone();
        trailing.push(0);
        assert!(dex_intent_txid(&trailing).is_err());
        assert!(dex_intent_txid(&[]).is_err());
        assert_eq!(
            wallet
                .validate_dex_intent(&encoded_address, "CAT", "1", "2", "3000", 100, 90, &preview)
                .expect("spent funding status"),
            IntentValidation::InputUnavailable
        );
        let bundle = wallet
            .wallet_transactions
            .get(&txid)
            .expect("the calculated intent is recorded")
            .transaction()
            .transparent_bundle()
            .expect("the intent has transparent outputs");
        assert_eq!(
            null_data_payload(bundle.vout[0].script_pubkey().0.0.as_slice()),
            Some(
                catecash_standing_sale_writer::encode_intent_record("CAT", "1", "2", "3000", 100)
                    .expect("the terms encode")
            )
        );
        assert_eq!(bundle.vout[1].value().into_u64(), 2_000);
        assert_eq!(bundle.vout[1].script_pubkey(), &source_script);

        let second_txid = TxId::from_bytes([8; 32]);
        let second_coin = TransparentCoin::from_parts(
            pepper_sync::wallet::OutputId::new(second_txid, 0),
            address_id,
            encoded_address.clone(),
            source_script,
            Zatoshis::from_u64(30_000).expect("the fixture value is valid"),
        );
        wallet.wallet_transactions.insert(
            second_txid,
            TransactionRecord::new_for_test(
                second_txid,
                ConfirmationStatus::Confirmed(BlockHeight::from_u32(20)),
            )
            .with_transparent_coins_for_test(vec![second_coin]),
        );
        wallet
            .wallet_transactions
            .get_mut(&txid)
            .expect("the calculated intent is recorded")
            .update_status(
                ConfirmationStatus::Confirmed(BlockHeight::from_u32(51)),
                0,
                false,
            );
        wallet.sync_state = SyncState::new_for_test(vec![ScanRange::from_parts(
            BlockHeight::from_u32(1)..BlockHeight::from_u32(61),
            ScanPriority::Scanned,
        )]);
        let block_hash = zcash_primitives::block::BlockHash([0xaa; 32]);
        wallet.wallet_blocks.insert(
            BlockHeight::from_u32(60),
            WalletBlock::from_parts(WalletBlockParts {
                block_height: BlockHeight::from_u32(60),
                block_hash,
                prev_hash: zcash_primitives::block::BlockHash([0x99; 32]),
                time: 0,
                txids: Vec::new(),
                tree_bounds: TreeBounds {
                    sapling_initial_tree_size: 0,
                    sapling_final_tree_size: 0,
                    orchard_initial_tree_size: 0,
                    orchard_final_tree_size: 0,
                    ironwood_initial_tree_size: 0,
                    ironwood_final_tree_size: 0,
                },
            }),
        );
        let accepted = DexIntentAcceptance {
            txid,
            seller: {
                let TransparentAddress::PublicKeyHash(hash) =
                    p2pkh_address(wallet.chain_type().network_type(), &encoded_address)
                        .expect("the seller address decodes")
                else {
                    unreachable!()
                };
                hex::encode(hash)
            },
            accepted_height: 51,
            scanned_height: 60,
            scanned_hash: block_hash.to_string(),
            confirmations: 10,
            record: catecash_standing_sale_writer::encode_intent_record(
                "CAT", "1", "2", "3000", 100,
            )
            .expect("the terms encode"),
        };
        for tag in [TESTNET_INTENT_TAG, MAINNET_INTENT_TAG] {
            let wrong_network = DexIntentAcceptance {
                record: catecash_standing_sale_writer::encode_intent_record_for_network(
                    tag, "CAT", "1", "2", "3000", 100,
                )
                .expect("the fixed Catecash fixture terms encode"),
                ..accepted.clone()
            };
            assert!(matches!(
                wallet.sign_dex_offer(&encoded_address, &wrong_network, 2_000),
                Err(WalletError::Dex(DexSigningError::InvalidTerms))
            ));
        }
        let offer = wallet
            .sign_dex_offer(&encoded_address, &accepted, 2_000)
            .expect("a confirmed accepted intent can be signed");
        catecash_standing_sale_writer::verify_intent_offer(&offer)
            .expect("the seller signature binds the fill");
        assert!(matches!(
            wallet.sign_dex_offer(&encoded_address, &accepted, 2_001),
            Err(WalletError::Dex(DexSigningError::InvalidTerms))
        ));
        for index in 0..2 {
            let mut changed = offer.clone();
            changed.seller[index].script_sig[1] ^= 1;
            assert!(catecash_standing_sale_writer::verify_intent_offer(&changed).is_err());
        }
        assert_eq!(
            offer.payout_zat,
            offer.seller[0].value_zat + offer.seller[1].value_zat + 3_000
        );
        let offer_json = serde_json::to_string(&offer).expect("the UniFFI offer serializes");
        let parsed: catecash_standing_sale_writer::SignedIntentOffer =
            serde_json::from_str(&offer_json).expect("the DEX offer parses without conversion");
        assert_eq!(parsed.intent_txid, offer.intent_txid);
        if let Ok(path) = std::env::var("CATE20_SIGNED_OFFER_FIXTURE") {
            std::fs::write(path, offer_json).expect("the interop fixture is written");
        }

        let wrong_record = DexIntentAcceptance {
            record: catecash_standing_sale_writer::encode_intent_record(
                "CAT", "2", "2", "3000", 100,
            )
            .expect("the altered terms encode"),
            ..accepted.clone()
        };
        assert!(
            wallet
                .sign_dex_offer(&encoded_address, &wrong_record, 2_000)
                .is_err()
        );
        let wrong_height = DexIntentAcceptance {
            accepted_height: 52,
            confirmations: 9,
            ..accepted.clone()
        };
        assert!(
            wallet
                .sign_dex_offer(&encoded_address, &wrong_height, 2_000)
                .is_err()
        );
        let external = pepper_sync::keys::transparent::encode_address(
            &wallet.chain_type(),
            TransparentAddress::PublicKeyHash([2; 20]),
        );
        assert!(wallet.sign_dex_offer(&external, &accepted, 2_000).is_err());
        let selected_second = TxId::from_bytes(offer.seller[1].txid);
        wallet
            .wallet_transactions
            .get_mut(&selected_second)
            .expect("the second seller input is recorded")
            .transparent_coins_mut()
            .iter_mut()
            .find(|coin| coin.output_id().output_index() == offer.seller[1].vout)
            .expect("the selected seller input is recorded")
            .set_spending_transaction(Some(TxId::from_bytes([0x79; 32])));
        if let Ok(replacement) = wallet.sign_dex_offer(&encoded_address, &accepted, 2_000) {
            assert_ne!(
                (replacement.seller[1].txid, replacement.seller[1].vout),
                (offer.seller[1].txid, offer.seller[1].vout)
            );
        }
        wallet
            .wallet_transactions
            .get_mut(&selected_second)
            .expect("the second seller input is recorded")
            .transparent_coins_mut()
            .iter_mut()
            .find(|coin| coin.output_id().output_index() == offer.seller[1].vout)
            .expect("the selected seller input is recorded")
            .set_spending_transaction(None);
        wallet.sync_state = SyncState::new_for_test(vec![ScanRange::from_parts(
            BlockHeight::from_u32(1)..BlockHeight::from_u32(101),
            ScanPriority::Scanned,
        )]);
        assert!(
            wallet
                .sign_dex_offer(&encoded_address, &accepted, 2_000)
                .is_err()
        );
        wallet.sync_state = SyncState::new_for_test(vec![ScanRange::from_parts(
            BlockHeight::from_u32(1)..BlockHeight::from_u32(61),
            ScanPriority::Scanned,
        )]);

        let (buyer_id, buyer_address) = wallet
            .generate_refund_addresses(1, ACCOUNT)
            .expect("the wallet derives a buyer address")
            .into_iter()
            .next()
            .expect("one buyer address was requested");
        let encoded_buyer =
            pepper_sync::keys::transparent::encode_address(&wallet.chain_type(), buyer_address);
        let buyer_spending = wallet
            .unified_spending_key(buyer_id.account_id())
            .expect("the buyer account has a spending key");
        let buyer_derived = buyer_spending
            .transparent()
            .derive_secret_key(
                TransparentKeyScope::from(buyer_id.scope()),
                buyer_id.address_index(),
            )
            .expect("the wallet derives the buyer key");
        let buyer_secret = secp256k1::SecretKey::from_secret_bytes(buyer_derived.to_secret_bytes())
            .expect("the buyer scalar is valid");
        let buyer_pubkey = secp256k1::PublicKey::from_secret_key(&buyer_secret).serialize();
        let buyer_funding_source = DexCoin {
            txid: [9; 32],
            vout: 0,
            value_zat: 300_000,
            pubkey: sender_pubkey.to_vec(),
            script_sig: Vec::new(),
        };
        let buyer_funding = catecash_standing_sale_writer::fund_buyer(
            buyer_funding_source,
            &sender_secret,
            &buyer_pubkey,
            100_000,
            5_000,
            20,
        )
        .expect("the fixture funds the buyer");
        let buyer_funding_tx = Transaction::read(buyer_funding.as_slice(), BranchId::Catecash)
            .expect("the buyer funding transaction parses");
        let buyer_funding_txid = buyer_funding_tx.txid();
        let buyer_output = &buyer_funding_tx
            .transparent_bundle()
            .expect("the buyer funding is transparent")
            .vout[0];
        let buyer_coin = TransparentCoin::from_parts(
            pepper_sync::wallet::OutputId::new(buyer_funding_txid, 0),
            buyer_id,
            encoded_buyer.clone(),
            buyer_output.script_pubkey().clone(),
            buyer_output.value(),
        );
        let expected_buyer = dex_coin(&buyer_coin, &buyer_pubkey);
        wallet.wallet_transactions.insert(
            buyer_funding_txid,
            TransactionRecord::from_parts(TransactionRecordParts {
                txid: buyer_funding_txid,
                status: ConfirmationStatus::Confirmed(BlockHeight::from_u32(20)),
                transaction: buyer_funding_tx,
                datetime: 0,
                transparent_coins: vec![buyer_coin],
                sapling_notes: Vec::new(),
                orchard_notes: Vec::new(),
                ironwood_notes: Vec::new(),
                outgoing_sapling_notes: Vec::new(),
                outgoing_orchard_notes: Vec::new(),
                outgoing_ironwood_notes: Vec::new(),
            }),
        );
        let fill = wallet
            .build_dex_fill(&encoded_buyer, &accepted, &offer)
            .expect("the buyer signs the verified offer");
        assert!(matches!(
            wallet.build_dex_fill_with_fee(&encoded_buyer, &accepted, &offer, Some(1)),
            Err(WalletError::Dex(DexSigningError::InvalidTerms))
        ));
        let custom_fee_fill = wallet
            .build_dex_fill_with_fee(&encoded_buyer, &accepted, &offer, Some(10_000))
            .expect("the buyer signs with a custom fee");
        assert_ne!(custom_fee_fill.raw_hex, fill.raw_hex);
        assert_eq!(fill.buyer.txid, expected_buyer.txid);
        assert_eq!(fill.buyer.vout, expected_buyer.vout);
        assert_eq!(fill.buyer.value_zat, expected_buyer.value_zat);
        let submission = serde_json::to_value(&fill).expect("the DEX request serializes");
        assert_eq!(submission["buyer"]["vout"], expected_buyer.vout);
        assert_eq!(submission["rawHex"], fill.raw_hex);
        let price = offer.payout_zat - offer.seller[0].value_zat - offer.seller[1].value_zat;
        assert_eq!(custom_fee_fill.fee_catemoto, "10000");
        assert_eq!(
            custom_fee_fill.required_catemoto,
            (price + 10_000).to_string()
        );
        assert_eq!(
            custom_fee_fill.change_catemoto,
            (expected_buyer.value_zat - price - 10_000).to_string()
        );
        assert_eq!(submission["txid"], fill.txid);
        assert_eq!(submission["feeCatemoto"], fill.fee_catemoto);
        assert_eq!(submission["requiredCatemoto"], fill.required_catemoto);
        assert_eq!(submission["changeCatemoto"], fill.change_catemoto);
        if let Ok(path) = std::env::var("CATE20_COMPLETED_FILL_FIXTURE") {
            std::fs::write(
                path,
                serde_json::to_string(&fill).expect("the fill serializes"),
            )
            .expect("the interop fill fixture is written");
        }
        let raw_fill = hex::decode(&fill.raw_hex).expect("the signed fill is hex encoded");
        catecash_standing_sale_writer::verify_intent_fill(&offer, &fill.buyer, &raw_fill)
            .expect("the buyer signature binds the payment and fill");
        let competing_buyer = DexCoin {
            txid: [0x66; 32],
            ..expected_buyer.clone()
        };
        let competing_raw = catecash_standing_sale_writer::buyer_fill_intent(
            &offer,
            competing_buyer.clone(),
            &buyer_secret,
            5_000,
        )
        .expect("another buyer can sign a competing fill");
        catecash_standing_sale_writer::verify_intent_fill(&offer, &competing_buyer, &competing_raw)
            .expect("the competing fill is valid on its own");
        let first_transaction = Transaction::read(raw_fill.as_slice(), BranchId::Catecash)
            .expect("the first fill parses");
        let competing_transaction = Transaction::read(competing_raw.as_slice(), BranchId::Catecash)
            .expect("the competing fill parses");
        assert_eq!(fill.txid, first_transaction.txid().to_string());
        assert_ne!(first_transaction.txid(), competing_transaction.txid());
        assert_eq!(
            first_transaction
                .transparent_bundle()
                .expect("the first fill is transparent")
                .vin[0]
                .prevout(),
            competing_transaction
                .transparent_bundle()
                .expect("the competing fill is transparent")
                .vin[0]
                .prevout()
        );
        let mut wrong_payment = offer.clone();
        wrong_payment.payout_zat += 1;
        assert!(
            wallet
                .build_dex_fill(&encoded_buyer, &accepted, &wrong_payment)
                .is_err()
        );
        let mut wrong_signature = offer.clone();
        wrong_signature.seller[0].script_sig[1] ^= 1;
        assert!(matches!(
            wallet.build_dex_fill(&encoded_buyer, &accepted, &wrong_signature),
            Err(WalletError::Dex(DexSigningError::InvalidSignature(_)))
        ));
        let wrong_seller = DexIntentAcceptance {
            seller: "00".repeat(20),
            ..accepted.clone()
        };
        assert!(
            wallet
                .build_dex_fill(&encoded_buyer, &wrong_seller, &offer)
                .is_err()
        );
        assert!(wallet.build_dex_fill(&external, &accepted, &offer).is_err());
        assert!(
            wallet
                .build_dex_fill(&encoded_address, &accepted, &offer)
                .is_err()
        );
        wallet
            .wallet_transactions
            .get_mut(&buyer_funding_txid)
            .expect("the buyer funding is recorded")
            .transparent_coins_mut()[0]
            .set_spending_transaction(Some(TxId::from_bytes([0x77; 32])));
        assert!(matches!(
            wallet.build_dex_fill(&encoded_buyer, &accepted, &offer),
            Err(WalletError::Dex(DexSigningError::InsufficientFunds))
        ));
        wallet
            .wallet_transactions
            .get_mut(&buyer_funding_txid)
            .expect("the buyer funding is recorded")
            .transparent_coins_mut()[0]
            .set_spending_transaction(None);
        let buyer_funding_record = wallet
            .wallet_transactions
            .remove(&buyer_funding_txid)
            .expect("the buyer funding is recorded");
        assert!(matches!(
            wallet.build_dex_fill(&encoded_buyer, &accepted, &offer),
            Err(WalletError::Dex(DexSigningError::InsufficientFunds))
        ));
        wallet
            .wallet_transactions
            .insert(buyer_funding_txid, buyer_funding_record);
        let wrong_block = DexIntentAcceptance {
            scanned_hash: "00".repeat(32),
            ..accepted.clone()
        };
        assert!(matches!(
            wallet.sign_dex_offer(&encoded_address, &wrong_block, 2_000),
            Err(WalletError::Dex(DexSigningError::StaleChain))
        ));
        let mut saved = Vec::new();
        let chain = wallet.chain_type();
        wallet
            .write(&mut saved, &chain)
            .expect("the wallet serializes before restart");
        let mut restarted =
            LightWallet::read(saved.as_slice(), chain).expect("the wallet reopens after restart");
        restarted
            .sign_dex_offer(&encoded_address, &accepted, 2_000)
            .expect("the accepted intent remains signable after restart");
        restarted
            .build_dex_fill(&encoded_buyer, &accepted, &offer)
            .expect("the buyer can fill after restart");
        restarted.wallet_blocks.insert(
            BlockHeight::from_u32(60),
            WalletBlock::from_parts(WalletBlockParts {
                block_height: BlockHeight::from_u32(60),
                block_hash: zcash_primitives::block::BlockHash([0xbb; 32]),
                prev_hash: zcash_primitives::block::BlockHash([0x99; 32]),
                time: 0,
                txids: Vec::new(),
                tree_bounds: TreeBounds {
                    sapling_initial_tree_size: 0,
                    sapling_final_tree_size: 0,
                    orchard_initial_tree_size: 0,
                    orchard_final_tree_size: 0,
                    ironwood_initial_tree_size: 0,
                    ironwood_final_tree_size: 0,
                },
            }),
        );
        assert!(
            restarted
                .sign_dex_offer(&encoded_address, &accepted, 2_000)
                .is_err()
        );
        assert!(
            restarted
                .build_dex_fill(&encoded_buyer, &accepted, &offer)
                .is_err()
        );
        wallet
            .wallet_transactions
            .get_mut(&txid)
            .expect("the accepted intent is recorded")
            .transparent_coins_mut()
            .into_iter()
            .find(|coin| coin.output_id().output_index() == 1)
            .expect("the accepted intent has an anchor")
            .set_spending_transaction(Some(TxId::from_bytes([0x78; 32])));
        assert!(
            wallet
                .sign_dex_offer(&encoded_address, &accepted, 2_000)
                .is_err()
        );
        wallet.sync_state = SyncState::new_for_test(vec![ScanRange::from_parts(
            BlockHeight::from_u32(1)..BlockHeight::from_u32(102),
            ScanPriority::Scanned,
        )]);
        assert!(
            wallet
                .build_dex_fill(&encoded_buyer, &accepted, &offer)
                .is_err()
        );
    }

    const ACCOUNT: zip32::AccountId = zip32::AccountId::ZERO;
    const TIP: u32 = 20;
    /// A payload under the 80-byte limit.
    const PAYLOAD: &[u8] = b"zingolib op_return payload";

    #[test]
    fn catecash_swap_key_matches_the_wallet_address() {
        let wallet = LightWallet::new(
            crate::config::ChainType::CatecashMainnet,
            crate::config::WalletConfig::MnemonicPhrase {
                mnemonic_phrase: zingo_test_vectors::seeds::HOSPITAL_MUSEUM_SEED.to_string(),
                no_of_accounts: NonZeroU32::new(1).expect("one is nonzero"),
                birthday: 1,
                wallet_settings: crate::wallet::WalletSettings::default(),
            },
        )
        .expect("the known seed constructs a Catecash wallet");
        let address = wallet
            .transparent_addresses()
            .values()
            .next()
            .expect("the seed wallet has one transparent address");
        let secret = secp256k1::SecretKey::from_secret_bytes(
            wallet
                .catecash_swap_key(address)
                .expect("the address belongs to the wallet"),
        )
        .expect("the derived key is a valid secp256k1 key");
        let public = secp256k1::PublicKey::from_secret_key(&secret);
        let decoded = crate::wallet::keys::transparent_address_from_encoded(
            zcash_protocol::consensus::NetworkType::CatecashMainnet,
            address,
        )
        .expect("the wallet address is valid");
        assert_eq!(decoded, TransparentAddress::from_pubkey(&public));
        assert!(wallet.catecash_swap_key("invalid address").is_err());
    }

    const SWAP_MEMO: &[u8] =
        b"OUT:3D67564CCA60B96A6A00D4D2CD81E1EA4AD052F3D7118CCBD2C9294A9D0C3B8A";
    const OP_DUP: u8 = 0x76;

    fn script(opcodes: &[u8], payload: &[u8]) -> Vec<u8> {
        [&[OP_RETURN], opcodes, payload].concat()
    }

    #[test]
    fn null_data_payload_reads_a_direct_push() {
        let length = u8::try_from(PAYLOAD.len()).expect("PAYLOAD is under MAX_DIRECT_PUSH");
        assert_eq!(
            null_data_payload(&script(&[length], PAYLOAD)),
            Some(PAYLOAD.to_vec())
        );
    }

    #[test]
    fn null_data_payload_reads_pushdata1_and_pushdata2() {
        let length =
            u16::try_from(SWAP_MEMO.len()).expect("SWAP_MEMO is under MAX_OP_RETURN_BYTES");
        let [low, high] = length.to_le_bytes();
        assert_eq!(
            null_data_payload(&script(&[OP_PUSHDATA1, low], SWAP_MEMO)),
            Some(SWAP_MEMO.to_vec())
        );
        assert_eq!(
            null_data_payload(&script(&[OP_PUSHDATA2, low, high], SWAP_MEMO)),
            Some(SWAP_MEMO.to_vec())
        );
    }

    #[test]
    fn null_data_payload_reads_an_empty_op_return() {
        assert_eq!(null_data_payload(&[OP_RETURN]), Some(Vec::new()));
    }

    #[test]
    fn null_data_payload_refuses_other_scripts_and_short_pushes() {
        let length = u8::try_from(PAYLOAD.len()).expect("PAYLOAD is under MAX_DIRECT_PUSH");
        assert_eq!(null_data_payload(&[OP_DUP]), None);
        assert_eq!(null_data_payload(&script(&[length], &PAYLOAD[1..])), None);
        assert_eq!(null_data_payload(&[]), None);
    }

    #[test]
    fn accepts_payload_at_the_limit() {
        let data = vec![0u8; MAX_OP_RETURN_BYTES];
        assert!(OpReturnData::new(data).is_ok());
    }

    #[test]
    fn rejects_payload_over_the_limit() {
        let data = vec![0u8; MAX_OP_RETURN_BYTES + 1];
        assert_eq!(
            OpReturnData::new(data),
            Err(OpReturnDataError::TooLong {
                len: MAX_OP_RETURN_BYTES + 1,
                max: MAX_OP_RETURN_BYTES,
            })
        );
    }

    #[test]
    fn accepts_empty_payload() {
        assert_eq!(OpReturnData::new(vec![]).unwrap().as_bytes(), b"");
    }

    #[test]
    fn preserves_the_payload_bytes() {
        let data = OpReturnData::new(PAYLOAD.to_vec()).unwrap();
        assert_eq!(data.as_bytes(), PAYLOAD);
    }

    #[test]
    fn token_transfer_payload_matches_the_mined_devnet_record() {
        let recipient =
            <[u8; 20]>::try_from(hex::decode("ff6ae4df120aecacc210375d3ec17bbd4e364884").unwrap())
                .unwrap();
        let payload = token_transfer_payload("ctest", "100", "2", recipient).unwrap();
        assert_eq!(
            hex::encode(payload.as_bytes()),
            "4341543201036374657374000000000000000000000000000000000000640000000000000002ff6ae4df120aecacc210375d3ec17bbd4e364884",
        );
    }

    #[test]
    fn token_deploy_payload_uses_fixed_supply_version() {
        let payload = token_deploy_payload("CATE").unwrap();
        assert_eq!(
            hex::encode(payload.as_bytes()),
            "4341543203014341544500000000"
        );
        assert!(token_deploy_payload("cate").is_err());
        assert!(token_deploy_payload("NINECHARS").is_err());
        assert!(token_deploy_payload("CAFÉ").is_err());
    }

    #[test]
    fn typed_devnet_token_records_match_node_candidate_bytes() {
        let deploy = typed_devnet_deploy_payload("CATE").unwrap();
        assert_eq!(deploy.as_bytes(), b"CATE:1:D:CAT2:D:CATE");
        assert_eq!(
            token_deploy_payload_for_chain(crate::config::ChainType::CatecashDevnet, "CATE")
                .unwrap(),
            deploy
        );
        let send = typed_devnet_transfer_payload("CATE", "100000000", "0", [0xab; 20]).unwrap();
        assert_eq!(
            send.as_bytes(),
            b"CATE:1:D:CAT2:T:CATE:100000000:0:ABABABABABABABABABABABABABABABABABABABAB"
        );
        assert!(send.as_bytes().len() <= MAX_OP_RETURN_BYTES);
        assert!(typed_devnet_deploy_payload("cate").is_err());
        assert!(typed_devnet_transfer_payload("CATE", "0", "0", [0xab; 20]).is_err());
        assert!(typed_devnet_transfer_payload("CATE", "01", "0", [0xab; 20]).is_err());
        assert!(typed_devnet_transfer_payload("CATE", "1", "00", [0xab; 20]).is_err());
        let longest = typed_devnet_transfer_payload(
            "ABCDEFGH",
            "4200000000000000000",
            "18446744073709551615",
            [0xab; 20],
        )
        .unwrap();
        assert_eq!(longest.as_bytes().len(), MAX_TYPED_DEVNET_OP_RETURN_BYTES);
        assert_eq!(
            OpReturnData::typed_devnet(vec![b'A'; MAX_TYPED_DEVNET_OP_RETURN_BYTES + 1]),
            Err(OpReturnDataError::TooLong {
                len: MAX_TYPED_DEVNET_OP_RETURN_BYTES + 1,
                max: MAX_TYPED_DEVNET_OP_RETURN_BYTES,
            })
        );
        // The node's 109-byte Devnet policy includes OP_RETURN, PUSHDATA1 and length.
        assert_eq!(longest.as_bytes().len() + 3, 109);
        assert_eq!(
            longest
                .payload_limit_for(crate::config::ChainType::CatecashDevnet)
                .unwrap(),
            106
        );
        assert!(
            longest
                .payload_limit_for(crate::config::ChainType::CatecashMainnet)
                .is_err()
        );
        let mut builder = zcash_transparent::builder::TransparentBuilder::empty();
        builder
            .add_null_data_output_with_limit(longest.as_bytes(), MAX_TYPED_DEVNET_OP_RETURN_BYTES)
            .unwrap();
        let script = builder.outputs()[0].script_pubkey().0.0.as_slice();
        assert_eq!(script.len(), 109);
        assert_eq!(&script[..3], &[OP_RETURN, OP_PUSHDATA1, 106]);
        assert_eq!(null_data_payload(script).unwrap(), longest.as_bytes());
        for chain in [
            crate::config::ChainType::CatecashMainnet,
            crate::config::ChainType::CatecashTestnet,
        ] {
            assert_eq!(
                token_deploy_payload_for_chain(chain, "CATE").unwrap(),
                token_deploy_payload("CATE").unwrap()
            );
            assert_eq!(
                token_transfer_payload_for_chain(chain, "CATE", "1", "0", [0xab; 20]).unwrap(),
                token_transfer_payload("CATE", "1", "0", [0xab; 20]).unwrap()
            );
        }
    }

    #[test]
    fn standard_transfer_uses_version_three() {
        let payload = token_transfer_payload("CATE", "100000000", "0", [7; 20]).unwrap();
        assert_eq!(&payload.as_bytes()[..14], b"CAT2\x03\x03CATE\0\0\0\0");
        assert!(token_transfer_payload("CaTe", "1", "0", [7; 20]).is_err());
    }

    /// An arbitrary external transparent (P2PKH) recipient address.
    fn recipient() -> TransparentAddress {
        TransparentAddress::PublicKeyHash([2u8; 20])
    }

    fn synced_wallet() -> LightWallet {
        SyntheticWalletBuilder::new(zingo_test_vectors::seeds::HOSPITAL_MUSEUM_SEED)
            .tip(TIP)
            .build()
    }

    /// Reserves a source address and sizes the fee for `payload`. Returns
    /// every value the build needs.
    fn send_fixture(
        wallet: &mut LightWallet,
        amount: u64,
        payload: &[u8],
    ) -> (
        TransparentAddressId,
        TransparentAddress,
        TransparentAddress,
        OpReturnData,
        Zatoshis,
        BlockHeight,
        Zatoshis,
    ) {
        let amount = Zatoshis::const_from_u64(amount);
        let data = OpReturnData::new(payload.to_vec()).expect("payload within limit");
        let recipient = recipient();
        let (source_id, source) = wallet
            .generate_refund_addresses(1, ACCOUNT)
            .expect("wallet can reserve a refund address")
            .into_iter()
            .next()
            .expect("one address requested, one returned");
        let target_height = wallet
            .get_migration_heights()
            .expect("height read")
            .expect("synced wallet has heights")
            .0;
        let fee = wallet
            .op_return_send_fee(&recipient, &data, target_height)
            .expect("fee estimate");
        (
            source_id,
            source,
            recipient,
            data,
            amount,
            target_height,
            fee,
        )
    }

    /// Reads raw bytes back into a `Transaction` for inspection.
    fn read_tx(wallet: &LightWallet, raw: &[u8], target_height: BlockHeight) -> Transaction {
        Transaction::read(
            raw,
            BranchId::for_height(&wallet.chain_type(), target_height),
        )
        .expect("bytes read back")
    }

    /// The send spends the source output, pays the recipient, carries the
    /// payload in an OP_RETURN, and has no change output.
    #[test]
    fn send_pays_recipient_carries_payload_and_has_no_change() {
        let mut wallet = synced_wallet();
        let amount_u64 = 100_000;
        let (source_id, source, recipient, data, amount, target_height, fee) =
            send_fixture(&mut wallet, amount_u64, PAYLOAD);

        let outpoint = OutPoint::new([7u8; 32], 0);
        let input_value = (amount + fee).expect("input value in range");
        let txout = TxOut::new(input_value, source.script().into());

        let raw = wallet
            .build_op_return_send_raw(
                ACCOUNT,
                source_id,
                outpoint,
                txout,
                &recipient,
                amount,
                &data,
                target_height,
            )
            .expect("send builds");
        let transaction = read_tx(&wallet, &raw, target_height);
        let bundle = transaction
            .transparent_bundle()
            .expect("a transparent transaction");

        crate::testutils::assertions::assert_null_data_send(bundle, PAYLOAD);
        assert_eq!(bundle.vin[0].prevout().n(), 0);
        assert_eq!(bundle.vin[0].prevout().hash(), &[7u8; 32]);

        let recipient_script: zcash_transparent::address::Script = recipient.script().into();
        let recipient_out = bundle
            .vout
            .iter()
            .find(|out| *out.script_pubkey() == recipient_script)
            .expect("a recipient output");
        assert_eq!(
            recipient_out.value(),
            amount,
            "recipient is paid the amount"
        );

        assert_eq!(
            (input_value - amount).and_then(|v| v - Zatoshis::ZERO),
            Some(fee),
            "input funds the payment and the fee exactly"
        );
    }

    /// The keyless fee is exact. An input worth amount plus that fee
    /// builds with no change output, for every push-encoding class of the
    /// payload and for a P2SH recipient. The builder's value-balance check
    /// rejects any other fee.
    #[test]
    fn keyless_fee_balances_the_built_transaction() {
        let mut wallet = synced_wallet();
        let amount = Zatoshis::const_from_u64(100_000);
        let p2sh = TransparentAddress::ScriptHash([3u8; 20]);
        let cases = [
            (recipient(), 0usize),
            (recipient(), 1),
            (recipient(), 75),
            (recipient(), 76),
            (recipient(), 80),
            (p2sh, 80),
        ];
        for (recipient, payload_len) in cases {
            let data = OpReturnData::new(vec![0xab; payload_len]).unwrap();
            let (source_id, source) = wallet.generate_refund_addresses(1, ACCOUNT).unwrap()[0];
            let target_height = wallet.get_migration_heights().unwrap().unwrap().0;
            let fee = wallet
                .op_return_send_fee(&recipient, &data, target_height)
                .unwrap();
            let txout = TxOut::new((amount + fee).unwrap(), source.script().into());
            let raw = wallet
                .build_op_return_send_raw(
                    ACCOUNT,
                    source_id,
                    OutPoint::new([7u8; 32], 0),
                    txout,
                    &recipient,
                    amount,
                    &data,
                    target_height,
                )
                .unwrap_or_else(|e| panic!("payload {payload_len} to {recipient:?}: {e}"));
            let transaction = read_tx(&wallet, &raw, target_height);
            assert_eq!(
                transaction.transparent_bundle().unwrap().vout.len(),
                2,
                "payload {payload_len}: recipient + OP_RETURN, no change"
            );
        }
    }

    /// The ZIP-317 fee is a positive multiple of the marginal fee. An
    /// 80-byte payload never costs less than a short one.
    #[test]
    fn fee_grows_with_payload_size() {
        let mut wallet = synced_wallet();
        let (_, _, _, _, _, _, short_fee) = send_fixture(&mut wallet, 100_000, b"short");
        let (_, _, _, _, _, _, max_fee) = send_fixture(&mut wallet, 100_000, &[0u8; 80]);

        assert!(
            u64::from(short_fee) >= 10_000,
            "at least the ZIP-317 grace floor"
        );
        assert_eq!(
            u64::from(short_fee) % 5_000,
            0,
            "a multiple of the marginal fee"
        );
        assert_eq!(
            u64::from(max_fee) % 5_000,
            0,
            "a multiple of the marginal fee"
        );
        assert!(
            max_fee >= short_fee,
            "a larger payload never costs less: {max_fee:?} vs {short_fee:?}"
        );
    }

    /// An input worth less than amount plus fee cannot balance. The build
    /// is refused.
    #[test]
    fn rejects_underfunded_input() {
        let mut wallet = synced_wallet();
        let (source_id, source, recipient, data, amount, target_height, fee) =
            send_fixture(&mut wallet, 100_000, PAYLOAD);

        let underfunded = ((amount + fee).unwrap() - Zatoshis::const_from_u64(1)).unwrap();
        let txout = TxOut::new(underfunded, source.script().into());

        let result = wallet.build_op_return_send_raw(
            ACCOUNT,
            source_id,
            OutPoint::new([7u8; 32], 0),
            txout,
            &recipient,
            amount,
            &data,
            target_height,
        );
        assert!(result.is_err(), "an underfunded send cannot balance");
    }

    /// An input worth more than amount plus fee cannot balance. The send
    /// has no change output to absorb the surplus. The build is refused.
    #[test]
    fn rejects_overfunded_input() {
        let mut wallet = synced_wallet();
        let (source_id, source, recipient, data, amount, target_height, fee) =
            send_fixture(&mut wallet, 100_000, PAYLOAD);

        let overfunded = (amount + (fee + Zatoshis::const_from_u64(1_000)).unwrap()).unwrap();
        let txout = TxOut::new(overfunded, source.script().into());

        let result = wallet.build_op_return_send_raw(
            ACCOUNT,
            source_id,
            OutPoint::new([7u8; 32], 0),
            txout,
            &recipient,
            amount,
            &data,
            target_height,
        );
        assert!(
            result.is_err(),
            "surplus with no change output cannot balance"
        );
    }

    /// An empty payload is a valid OP_RETURN. The build succeeds.
    #[test]
    fn accepts_empty_payload_send() {
        let mut wallet = synced_wallet();
        let (source_id, source, recipient, data, amount, target_height, fee) =
            send_fixture(&mut wallet, 100_000, b"");

        let txout = TxOut::new((amount + fee).unwrap(), source.script().into());
        let raw = wallet
            .build_op_return_send_raw(
                ACCOUNT,
                source_id,
                OutPoint::new([7u8; 32], 0),
                txout,
                &recipient,
                amount,
                &data,
                target_height,
            )
            .expect("empty-payload send builds");
        let transaction = read_tx(&wallet, &raw, target_height);
        assert_eq!(
            transaction
                .transparent_bundle()
                .expect("transparent")
                .vout
                .len(),
            2,
            "recipient + empty OP_RETURN"
        );
    }
}
