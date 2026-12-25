# HiveDEX NFTs (test)

An NFT ledger for Hive, based on the open-source [HiveDEX](https://github.com/CryptoGnome/hivedex) code by HiveSwap.
Run by [@pinkfloyd878](https://peakd.com/@pinkfloyd878). Try it at **https://hivedex.exchange/nft**

Every collection, mint and sale is posted to Hive. This node reads the blocks and works out who owns what. Every node
that reads the same blocks should get exactly the same ledger, so nobody has to trust ours. **Running one and comparing
is the most useful thing you can do to help.**

This is a test. It isn't part of the official HiveDEX, no outsider has reviewed the code yet, the rules can change, and
nothing made on the test chain carries over to the real launch. Sales use real HIVE and tokens, so keep them small.

## Run a node

You need Docker, about 400 MB of free memory, and 5 GB of free disk to be safe. The node only reads. It holds no keys,
can't post or spend anything, and doesn't touch a HiveDEX node on the same computer.

```bash
git clone --depth 1 -b ready https://github.com/chrism878/hivedex-nfts.git
cd hivedex-nfts
sha256sum -c SHA256 && docker compose up -d --build
```

The `ready` branch holds a finished 64-bit Intel/AMD Linux program that GitHub built from `main`. To build it yourself,
clone `main` and use `docker compose -f docker-compose.source.yml up -d --build`. That needs about 4 GB of memory.

**Compare your ledger with ours** after a few minutes:

```bash
bash compare.sh
```

`SAME` means your node worked out the same NFT ledger as ours. If it says `DIFFERENT`, please open an issue with what
it printed: that's exactly the kind of problem we want to find.

NFTs are ready within minutes. HiveDEX's token history takes longer, about 2 hours on a small server. Until then
the node may stop and wait at the first sale paid in a token.

| To | Run |
|---|---|
| See how it's doing | `curl -s http://127.0.0.1:8095/health` |
| Read the log | `docker compose logs --tail 50` |
| Update | `git fetch --depth 1 origin ready && git reset --hard FETCH_HEAD && docker compose up -d --build` |
| Remove it and its data | `docker compose down -v` |

It checks its token ledger against `https://rpc.hive-swap.com` every minute. To use another HiveDEX node, put
`HIVEDEX_RPC=https://your-node` in a file named `.env` and start it again.

## What's in here

| File | What's in it |
|---|---|
| `src/ops.rs` | The actions people can post, and the checks on each one |
| `src/chain.rs` | Applying blocks, ownership, fees, fingerprints |
| `src/ledger.rs` | HiveDEX's token ledger, run inside this node to check token payments |
| `src/main.rs` | The node: follows Hive and answers questions |
| `tests/` | Tests with made-up blocks. Token payments are tested against HiveDEX's real code |

Run the tests with `cargo test`. The website isn't in this repository.

## Asking the node

It answers on `http://127.0.0.1:8095`, only from the computer it runs on:

| Address | Answer |
|---|---|
| `/health` | How far along it is, and its fingerprint |
| `/v1/collections`, `/v1/collections/CODE` | Collections. Lists take `?after=` and `?limit=` (100 at most) |
| `/v1/collections/CODE/nfts`, `/v1/nfts/CODE/ID` | NFTs |
| `/v1/accounts/NAME/nfts` | What an account owns. Here `?after=` is `CODE/ID` |
| `/v1/market` | What's for sale. Takes `?code=`, `?currency=`, `?sort=new`, `low` or `high`, `?offset=` |
| `/v1/activity` | What went through or was refused, and why. Takes one of `?tx=`, `?account=`, `?nft=CODE/ID`, `?code=`, and `?before=SEQ` |
| `/v1/state-root/BLOCK`, `/v1/snapshot` | Fingerprints for comparing nodes |

## Actions

Posted to Hive as `custom_json`, signed with one Active key. `nft.set_fields` can use a Posting key instead.
Up to 50 NFTs per action, and 8 KB. ID: `hivedex-nft`, or `hivedex-nft-test` for testing.

| Action | Who | Fields |
|---|---|---|
| `nft.create` | Whoever paid for the code | `code`, `max_supply`, `royalty_bps` (500 = 5%), `metadata`, `fields` |
| `nft.mint` | Creator or approved minters | `code`, `items`: `to`, `name`, `image`, `image_sha256`, `fields` |
| `nft.transfer` | Owner | `nfts`: `code` and `id`, `to`, `memo` |
| `nft.burn` | Owner | `nfts` |
| `nft.list` | Owner | `nfts`, `price`, such as `10.000 HIVE`, `10.000 HBD` or `500.000000 HASHSCORE` |
| `nft.unlist` | Owner | `nfts` |
| `nft.set_fields` | Creator or the field's editors | `code`, `nfts`: `id` and `fields` |
| `nft.add_field` | Creator | `code`, `name`, `type`, `permanent`, `editors` |
| `nft.set_editors` | Creator | `code`, `name`, `editors` |
| `nft.set_meta` | Creator | `code`, `metadata` |
| `nft.lower_limits` | Creator | `code`, `max_supply`, `royalty_bps` |
| `nft.set_minter` | Creator | `code`, `account`, `allowed` |
| `nft.close_minting` | Creator | `code` |

Before `nft.create`, pay the creation fee with the memo `hivedex-nft-test:reserve:CODE`: two transfers in one Hive
transaction, as described under "Who gets the fees". `nft.create` can go in that same transaction. The code is held for
1,000 blocks, about 50 minutes.

## Fields

Like Hive Engine data properties. The creator sets them up for the whole collection, up to 32, at creation or later:

```json
"fields": {
  "type":  {"type": "string", "permanent": true},
  "level": {"type": "number", "editors": ["gamebot"]}
}
```

- Types: `number`, `string`, `boolean`. Numbers are whole; put a decimal in a string field.
- A permanent field can be filled in once on each NFT, then never changed.
- The creator can always edit a field that isn't permanent, plus up to 10 editors.
- Names are 1 to 25 letters and digits. `Level` and `level` count as the same name.
- Not included yet: locking tokens inside NFTs, and lending.

## Sales

A listed NFT can't be sent or burned until it's sold or unlisted. Buying takes two transactions from the buyer:

1. **Reserve:** pay 0.1% of the price (at least 0.001) to the fee account, memo `ID:hold:CODE/NUMBER:PRICE`.
   Nobody else can buy it for the next 60 blocks, about 3 minutes, and the seller can't change it.
   The node then lists, under `listing.hold.payments`, exactly who has to be paid what.
2. **Pay:** one transaction with every one of those payments, each with the memo `ID:buy:CODE/NUMBER`.

**Prices in HiveDEX tokens** work the same, for the tokens listed in `ChainConfig` (HASHSCORE and SWAP). Reserving
costs 0.010 HIVE. The payment is one HiveDEX `token.transfer_many` that pays everyone, with the same `buy` memo.
Posting one proves nothing by itself, so the node runs HiveDEX's own ledger code and checks that it went through.
On first start that ledger reads HiveDEX's whole history. Until it has caught up, HIVE and HBD sales work as usual,
but the node waits at the first block that holds a token payment. Every minute it compares fingerprints with
`HIVEDEX_RPC`, and waits if they differ.

When HiveDEX changes its rules, update the `rev` of the `hivedex-*` lines in `Cargo.toml` before the change takes effect.

Never pay before the node shows the reservation: a payment that doesn't match one has already gone to the seller.
A late payment still counts if nobody else has reserved the NFT and the seller hasn't changed the listing.

The market gets 1%, shared as below, the creator gets the royalty, and the seller gets the rest. Nobody has to pay themselves.

## Who gets the fees

| Fee | @hivedex.exchange | @hive-swap.com |
|---|---|---|
| New collection, 50 HIVE | 25 | 25 |
| 1% of each sale | half | half |
| Reserving an NFT, 0.1% | all | |

The payer pays each account directly, so nobody holds the other's money or has to pay it out later. When an amount
can't be halved exactly, the odd smallest unit goes to @hivedex.exchange. An account never has to pay itself.

Creating a collection takes one transaction with both transfers, each with the memo `ID:reserve:CODE`, to
@hivedex.exchange and @hive-swap.com. `/health` shows the accounts and the creation fee that apply right now.

The test chain (`hivedex-nft-test`) charges 0.002 HIVE to create a collection, and has shared its fees since block
112,829,200. Before that it charged 0.001 HIVE, all to @hivedex.exchange.

## Changing the fees after launch

Add a rule to `fees` in `src/chain.rs` with a future block. Every node has to update before that block.
Never edit the rules already there, or nodes will disagree about the past.

## License

MIT or Apache-2.0, your choice, the same as HiveDEX.
