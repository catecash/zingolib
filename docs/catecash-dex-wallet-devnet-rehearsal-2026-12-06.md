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

The seller and buyer used different transparent addresses from the same
standard Devnet test wallet seed. An additional rehearsal with independent
wallet seeds remains open. The original wallet file stayed under the ignored
`.local/catecash-test-wallets/` directory; the rehearsal used a restricted
temporary copy. No key material was sent to the DEX or relay.
