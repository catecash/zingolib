# Catecash Testnet DEX rehearsal

The `catecash_dex_testnet_rehearsal` example uses the dedicated seller wallet
at `../../.local/catecash-test-wallets/testnet/catecash-testnet-wallet.dat`
and creates `dex-independent-buyer-wallet.dat` beside it. The wallet files
stay in the workspace's ignored `.local` directory. Back them up before a
funded run. The Devnet example remains available separately.

The runner requires `DEX_TESTNET_BROADCAST=1`. It checks the Testnet genesis
and active intent height before opening wallets or broadcasting. Default
endpoints are `https://relay-testnet.catecash.com` and
`https://wallet-testnet.catecash.com:443`; `DEX_TESTNET_RELAY` and
`DEX_TESTNET_INDEXER` override them. Use only matching Testnet endpoints.
While the public `/dex/*` route is closed, set `DEX_TESTNET_DEX` to the local
HTTP endpoint of a private SSH tunnel to the Testnet DEX loopback port, such
as `http://127.0.0.1:19090`. The runner sends `/dex/*` requests through that
tunnel and strips the `/dex` prefix for the DEX service. Token `/status`,
`/balance/*`, and `/intent/*` requests continue through the public relay.

From `source/zingolib`, after the Testnet intent backend is active:

```sh
DEX_TESTNET_BROADCAST=1 cargo run -p zingolib --example catecash_dex_testnet_rehearsal
```

The runner funds a separate buyer output, waits ten blocks, broadcasts an
`IOSROUND` intent for one raw unit at 1000 catemoto, waits ten blocks, checks
the indexed active intent for the seller and ticker, lists the signed
offer, completes the buyer fill, and waits for the relay and token indexer to
report completion. Console output contains transaction IDs and state checks.

To stop after buyer funding, set `DEX_TESTNET_FUND_ONLY=1`. To resume an
accepted intent, set `DEX_TESTNET_INTENT_TXID` to its transaction ID. To stop
after listing, set `DEX_TESTNET_SIGN_ONLY=1`. An accepted indexed intent
activates the seller and ticker lock. Protocol tests cover rejection of later
transfers and sales during that lock; the live runner checks the accepted
intent through the public relay endpoint.
