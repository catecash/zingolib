# Catecash Devnet DEX wallet rehearsal, December 6, 2026

The Rust wallet signed the seller intent, seller offer, and buyer fill. The
hosted Devnet DEX broadcast the completed transaction. The relay applied the
token movement after native confirmation.

| Stage | Transaction | Observation |
| --- | --- | --- |
| Intent | `28f1e8485f99f8011b7ae6a8b5209227cdf1099f8d65fa8836f36c96ad06024c` | Relay accepted at height 46,803; seller signed after ten confirmations. |
| Fill | `a72a5704d9e4450dc9b2cf2a361fbf662a3a4c6d71398b11f1ef55a20e84a837` | DEX `complete` with one confirmation; relay `filled` at height 46,817. |

The intent committed one atomic IOSDVQ unit at `priceCatemoto: "5000"`.
The confirmed fill paid 9,000 catemoto to the seller. Its two seller inputs
were worth 2,000 catemoto each, so the seller received the exact 5,000
catemoto price. The buyer supplied a 20,000-catemoto input, received 11,000
catemoto in change, and paid a 4,000-catemoto transaction fee. The relay
reduced the seller's IOSDVQ balance from `4199999999800000000` to
`4199999999799999999` and increased the buyer's from `200000000` to
`200000001`.

The first fill submission returned `relay_stale` while the DEX node and
relay tips differed. The offer remained open. The rehearsal resumed the
same intent and offer, retried when tips matched, and completed. The
`catecash_dex_devnet_rehearsal` example supports this resume path.

That first fill used different transparent addresses from the same standard
Devnet test wallet seed. A second funded swap used independent wallet seeds:

| Stage | Transaction | Observation |
| --- | --- | --- |
| Buyer funding | `85dca5342a59ceddad23ec115c49160a9e0465171c813361d974df26a0b6c409` | Rust wallet sent 5,000 catemoto to the new buyer wallet and 1,000 catemoto seller change. |
| Intent | `d5d32839fb348a51ff745017d02ec9d9a4f7cc4abea8308735f518060ee584d6` | Relay accepted at height 46,846 with `priceCatemoto: "1000"`. |
| Fill | `eae70158bdf73ba45d3d64a5490f302bf9c251ccbc43708dc44ca635d0c22de8` | DEX `complete` with two confirmations; relay `filled` at height 46,859. |

The second fill paid 4,000 catemoto to the seller from a 2,000-catemoto
intent anchor and a 1,000-catemoto seller input. The net native payment was
1,000 catemoto; the buyer's 5,000-catemoto input paid the remaining 4,000
catemoto transaction fee. The relay reduced the seller's IOSDVQ balance
from `4199999999799999999` to `4199999999799999998` and credited one atomic
unit to the independent buyer address
`yPgMJDFwuwJnF4EtmA3qxB7oP6ED5CYzBkC`.

The original standard wallet stayed under the ignored
`.local/catecash-test-wallets/` directory. The seller used a restricted
temporary copy. The independent buyer wallet was moved to the ignored
`devnet/dex-independent-buyer-wallet.dat` for future recovery and testing.
No key material was sent to the DEX or relay.

The example requires `DEX_DEVNET_BROADCAST=1` and
`DEX_DEVNET_WALLET_COPY` pointing to a restricted copy of the standard
wallet. Set `DEX_DEVNET_INDEPENDENT_BUYER=1` and either
`DEX_DEVNET_BUYER_DIR` for a new wallet or `DEX_DEVNET_BUYER_WALLET`
for an existing wallet file. Set `DEX_DEVNET_INTENT_TXID` to resume an
existing listed intent after a transient relay response.

The focused Rust wallet test also signs two distinct fills against one offer
and verifies that both spend the same seller anchor outpoint. They are
competing native transactions, so only one can confirm.
