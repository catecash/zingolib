# Catecash Testnet DEX funded rehearsal, 2026-12-17

The dedicated Catecash game test wallets completed one confirmed-intent trade on Testnet. Wallet files stayed under the ignored `.local/catecash-test-wallets/testnet/` directory. A mode 0600 seller wallet backup was made there before broadcasting. The runner used a localhost SSH tunnel to the Testnet DEX while the public `/dex/*` route was closed.

| Step | Transaction | Chain result |
| --- | --- | --- |
| Buyer funding | [`a141a07f0e97786462183452502088f10d0d1382a6a40dfdd4ed13270722ed3a`](https://scan-testnet.catecash.com/api/tx/a141a07f0e97786462183452502088f10d0d1382a6a40dfdd4ed13270722ed3a) | Output 0 funded the independent buyer with 5,000 catemoto. Block `03962f13dc7228792722b753c06da40b6e91d941167e87ad3d9f6ab7a794ebf0`. |
| Seller intent | [`43199fafef45e95391701026821aee3ded467e5796ffd698a43f2eec1c01e461`](https://scan-testnet.catecash.com/api/tx/43199fafef45e95391701026821aee3ded467e5796ffd698a43f2eec1c01e461) | Accepted at height 81,315. The indexed intent bound seller `3202e3a84104de91d3fc09a90a4d3b9b1a728efd`, ticker `IOSROUND`, one raw unit, and a 1,000 catemoto price. Block `030d80288c47aeb27499fdf5e8efe5366c2891660eea6b6d85d8ff14f5a69c71`. |
| Buyer fill | [`e8c96b254a0a239a73a01567a4bda9a467e467b93aa9a6350f622ae6cebd20c2`](https://scan-testnet.catecash.com/api/tx/e8c96b254a0a239a73a01567a4bda9a467e467b93aa9a6350f622ae6cebd20c2) | Confirmed in block `051bf710ab57b688da4bcb8c41da054af5fac5b2a5c0af180fc915b619752366`. Inputs spent intent outputs `:1` and `:2` and buyer funding output `:0`. The DEX reported `complete`; the token relay reported the same fill transaction and `filled`. |

At relay tip 81,327, the seller's `IOSROUND` balance was 4,199,999,999,999,999,999 raw units, down one from the pre-trade balance. Independent buyer `EMCHbdTQvQTiXQaFb4xenf2W4fimnYXUFT3` held one raw unit. The seller's next nonce was `1`. The relay was caught up to its tip. The seller's public CATE balance was 99,989,000 catemoto after the test.

The first buyer funding attempt was rejected for a Devnet consensus branch ID before any chain transaction was accepted. Writer revision `775c87c` and zingolib revision `cdcafcbe5` corrected the Testnet transaction branch. The second funding attempt confirmed. No wallet material was put in Git or a container image.

The seller and ticker reservation continues to block all later debits of that ticker through fill or expiry, including transfers and sales. Protocol regression tests cover same-seller rejection, unrelated holders, and other tickers. This funded run checked the indexed accepted intent and its fill. It did not broadcast a competing transfer or force a chain reorganization.
