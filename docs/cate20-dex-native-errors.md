# Catecash DEX native signing errors

## Seller confirmation

`cate20_dex_validate_intent` reads the wallet and checks the reviewed transaction.
Only `Valid` permits submission. `FeeChanged`, `InputUnavailable`, and
`TransactionExpired` require a replacement preview and another confirmation.
`IntentExpired`, `InvalidTerms`, and `StaleWalletData` require updated terms
or wallet data. The caller also checks the latest relay nonce and balance.

## Seller intent preview

`cate20_dex_preview_intent` returns `Cate20DexPreviewResult`. The Swift bridge
encodes a successful result as `{ "kind": "preview", "preview": … }` and an
expected failure as `{ "kind": "error", "code": "invalid_terms" }`.

| UniFFI error | Mobile code | Cause |
| --- | --- | --- |
| `InvalidTerms` | `invalid_terms` | Invalid or expired terms, or inconsistent signed outputs |
| `StaleWalletData` | `stale_wallet_data` | Missing or incomplete sync data, stale chain, or spent input |
| `InsufficientFunds` | `insufficient_funds` | Confirmed funding cannot cover the anchor and fee |

Unexpected native failures use the throwing channel. The seller screen shows
a localized signing error and requires a new preview.

## Other signing calls

The UniFFI error variant name is the stable code delivered to the mobile wallet.
The message is diagnostic text. The app selects display text by code.

| Code | Native call | Cause |
| --- | --- | --- |
| `DexInvalidTerms` | Build intent, sign offer, complete fill | Invalid terms, address ownership, or intent and offer mismatch |
| `DexStaleChain` | Sign offer, complete fill | Relay indexed block or node prevout differs from the wallet chain |
| `DexIntentMissing` | Sign offer | The confirmed intent transaction is absent from the wallet |
| `DexIntentExpired` | Sign offer, complete fill | The current wallet height reaches the intent expiry |
| `DexSpentInput` | Sign offer, complete fill | A required seller input is spent or unavailable |
| `DexInvalidSignature` | Sign offer, complete fill | Seller signature or public key verification fails |
| `DexInsufficientFunds` | Build intent, complete fill | Confirmed native CATE funding is insufficient |

The DEX submits signed intent and fill transactions to the node. Its HTTP
response supplies `node_rejected` or `broadcast_unknown` when submission fails
or has an ambiguous result. Those codes do not originate from UniFFI.
