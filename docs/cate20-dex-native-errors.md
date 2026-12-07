# Catecash DEX native signing errors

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
