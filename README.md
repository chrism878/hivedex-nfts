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

**Then get on the list** at https://hivedex.exchange/nft#/nodes, where everyone can see that your ledger matches. Your node
needs a web address for that: see "A public address" below.

NFTs are ready within minutes. HiveDEX's token history takes longer, about 2 hours on a small server. Until then
the node may stop and wait at the first sale paid in a token.

| To | Run |
|---|---|
| See how it's doing | `curl -s http://127.0.0.1:8095/health` |
| Read the log | `docker compose logs --tail 50` |
| Update | `git fetch --depth 1 origin ready && git reset --hard FETCH_HEAD && docker compose up -d --build` |
| Remove it and its data | `docker compose down -v` |

**Update to 0.6.1 or later before January 5, 2027, about 13:00 UTC** (Hive block 113,150,000). HiveDEX's rules change at that
block, and an older version can no longer check sales paid in tokens. The NFT rules are the same, and nothing starts over.

If you installed it before December 29, 2026, please update. The test chain started over at block 112,945,000 with new
rules, and an older version works out a different ledger. After updating, it throws the old one away by itself.

It checks its token ledger against `https://rpc.hive-swap.com` every minute. To use another HiveDEX node, put
`HIVEDEX_RPC=https://your-node` in a file named `.env` and start it again.

## What's in here

| File | What's in it |
|---|---|
| `src/ops.rs` | The actions people can post, and the checks on each one |
| `src/chain.rs` | Applying blocks, ownership, fees, fingerprints |
| `src/ledger.rs` | HiveDEX's token ledger, run inside this node to check token payments |
| `src/main.rs` | The node: follows Hive and answers questions |
| `src/nodes.rs`, `src/check.rs`, `src/uptime.rs` | The list of nodes, and asking each one how it's doing |
| `src/archive.rs` | The whole ledger in one file to download |
| `src/guard.rs` | Limits for visitors from the internet |
| `REVIEW.md` | For anyone checking the payment rules. Please do! |
| `tests/` | Tests with made-up blocks. Token payments are tested against HiveDEX's real code |

Run the tests with `cargo test`. The website isn't in this repository.

## Asking the node

It answers on `http://127.0.0.1:8095`, only from the computer it runs on unless you give it a public address:

| Address | Answer |
|---|---|
| `/health` | How far along it is, and its fingerprint |
| `/v1/collections`, `/v1/collections/CODE` | Collections. Lists take `?after=` and `?limit=` (100 at most) |
| `/v1/collections/CODE/nfts`, `/v1/nfts/CODE/ID` | NFTs, with what their template gives them filled in |
| `/v1/collections/CODE/templates`, `/v1/collections/CODE/templates/NUMBER` | Templates |
| `/v1/accounts/NAME/nfts` | What an account owns. Here `?after=` is `CODE/ID` |
| `/v1/market` | What's for sale. Takes `?code=`, `?currency=`, `?sort=new`, `low` or `high`, `?offset=` |
| `/v1/activity` | What went through or was refused, and why. Takes one of `?tx=`, `?account=`, `?nft=CODE/ID`, `?code=`, and `?before=SEQ` |
| `/v1/state-root/BLOCK` | Fingerprint after a block, for comparing nodes |
| `/v1/snapshot` | One fingerprint of the whole ledger right now. Only from the server itself |
| `/v1/nodes` | Who runs a node, and how each one is doing |
| `/v1/archive`, `/v1/archive/download` | The whole ledger in one file, and its fingerprint |

## A public address

Put a web server with https in front of the node and point it at port 8095. Caddy does the certificate by itself:

```
nft.example.com {
	reverse_proxy 127.0.0.1:8095
}
```

Visitors get 20 questions a second each, with bursts of 40. The node goes by the last address in `X-Forwarded-For`, but
only when the request comes from this computer or a private network. Anything from there without that header isn't
limited, so the web server has to set it. Caddy does.

**Get on the list:** press "Add my node" at https://hivedex.exchange/nft#/nodes, or post this to Hive yourself with a
Posting key, under the chain's ID. One node for each account. Posting again replaces it.

```json
{"op": "node.announce", "name": "My node", "url": "https://nft.example.com", "region": "US-East"}
{"op": "node.remove"}
```

The list isn't part of the NFT ledger, so it never changes a fingerprint. A node with `CHECK_NODES=true` asks everyone
on it once a minute whether they're up and compares fingerprints. It connects only to public addresses over https.
`PUBLIC_URL` is a node's own address, shown as the archive.

## The archive

Every node saves the whole ledger to one file at every block that divides by 28,800, about once a day, and the first
time as soon as it has caught up. At the same block every node's file has the same fingerprint. To check one you downloaded:

```bash
docker compose cp FILE nft-node:/data/check.gz && docker compose exec nft-node hivedex-nftd check-archive /data/check.gz
```

It's gzipped text: which block it's from, then a line for each entry, then the number of entries and their fingerprint.

## Actions

Posted to Hive as `custom_json`, signed with one Active key. `nft.set_fields` can use a Posting key instead.
Up to 50 NFTs per action, and 8 KB. ID: `hivedex-nft`, or `hivedex-nft-test` for testing.

| Action | Who | Fields |
|---|---|---|
| `nft.create` | Whoever paid for the code | `code`, `max_supply` (1 to 1,000,000,000, or `null` for no limit), `royalty_bps` (500 = 5%), `metadata`, `fields` |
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
| `nft.set_currencies` | Creator | `code`, `currencies`, such as `["HIVE", "LIMITLESS"]`, or `null` for all of them |
| `nft.create_template` | Creator, with a fee | `code`, `name`, `image`, `image_sha256`, `fields`, `max_copies` |
| `nft.set_template` | Creator, before the first copy | The same, plus `template` |
| `nft.limit_template` | Creator | `code`, `template`, `max_copies` |
| `nft.mint_template` | Creator or approved minters | `code`, `template`, `items`: `to`, `copies`, `fields` |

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

## Maximum supply

A collection has a maximum supply, or none (`"max_supply": null`). One without a limit can be given one later with
`nft.lower_limits`. After that it can only go down, never up or away. Leaving `max_supply` out of `nft.create` is
refused.

## Mint credits

Minting one NFT uses one of the collection's credits, with or without a template. A new collection starts with 10,000.
After that anyone can buy more for it: send HIVE to @hivedex-nft-fees with the memo `ID:credits:CODE`. Each 0.001 HIVE
buys 10. Buying and minting can go in one transaction, in that order.

- They belong to the collection, so its creator and approved minters share them. They can't be sent on or paid back.
- Burning an NFT doesn't give its credit back.
- A payment for a code that doesn't exist, in HBD, or after minting was closed is refused. The money has still moved, and
  the refusal is on record, so it can be paid back by hand.

## Templates

Set a card up once, then mint copies of it by number. `{"op": "nft.mint_template", "code": "STAR", "template": 123,
"items": [{"to": "pinkfloyd878", "copies": 3}]}` mints three. Templates are optional: `nft.mint` works as before.

- **Fee:** 0.010 HIVE, half to each fee account, in the same Hive transaction as `nft.create_template`. Both transfers
  have the memo `ID:template:CODE`. Two templates in one transaction need twice the fee in each transfer.
- **Limit:** `max_copies`, or leave it out so only the collection's maximum supply applies. It can be lowered, or
  added later, but never raised or removed. Burning a copy doesn't make room for another.
- **Locked after the first copy:** the name, image and fields. Until then the creator can replace them.
- **Fields:** a permanent field in the template is the same on every copy for good. The others are starting values,
  and each copy can change them.
- Each copy knows its `template` and its `copy` number. Its name and image are kept only in the template.

## Sales

A listed NFT can't be sent or burned until it's sold or unlisted. Buying takes two transactions from the buyer:

1. **Reserve:** pay 0.1% of the price (at least 0.001) to the fee account, memo `ID:hold:CODE/NUMBER:PRICE`.
   Nobody else can buy it for the next 60 blocks, about 3 minutes, and the seller can't change it.
   The node then lists, under `listing.hold.payments`, exactly who has to be paid what.
2. **Pay:** one transaction with every one of those payments, each with the memo `ID:buy:CODE/NUMBER`.

**Prices in HiveDEX tokens** work the same, for any token on HiveDEX, from the block after it was created. The
price is written with exactly as many decimals as the token has, and is at least 100 of its smallest unit. Reserving
costs 0.010 HIVE. The payment is one HiveDEX `token.transfer_many` that pays everyone, with the same `buy` memo.
Posting one proves nothing by itself, so the node runs HiveDEX's own ledger code and checks that it went through.
On first start that ledger reads HiveDEX's whole history. Until it has caught up, HIVE and HBD sales work as usual,
but the node waits at the first block that holds a token payment. Every minute it compares fingerprints with
`HIVEDEX_RPC`, and waits if they differ.

**Choosing currencies:** the creator can say which of HIVE, HBD and HiveDEX tokens the collection's NFTs can be sold for,
and change it at any time. When one is removed, NFTs already listed in it can't be reserved until the owner lists them in
another. A buyer who had already reserved one can still pay.

When HiveDEX changes its rules, update the `rev` of the `hivedex-*` lines in `Cargo.toml` before the change takes effect.

Never pay before the node shows the reservation: a payment that doesn't match one has already gone to the seller.
A late payment still counts if nobody else has reserved the NFT and the seller hasn't changed the listing.

The market gets 1%, shared as below, the creator gets the royalty, and the seller gets the rest. Nobody has to pay themselves.

## Who gets the fees

| Fee | @hivedex.exchange | @hivedex-nft-fees |
|---|---|---|
| New collection, 50 HIVE | 25 | 25 |
| 1% of each sale | half | half |
| New template, 0.010 HIVE | 0.005 | 0.005 |
| Reserving an NFT, 0.1% | all | |
| Mint credits | | all |

The payer pays each account directly, so nobody holds the other's money or has to pay it out later. When an amount
can't be halved exactly, the odd smallest unit goes to @hivedex.exchange. An account never has to pay itself.

Creating a collection takes one transaction with both transfers, each with the memo `ID:reserve:CODE`, to
@hivedex.exchange and @hivedex-nft-fees. `/health` shows the accounts and the creation fee that apply right now.

The test chain (`hivedex-nft-test`) charges 0.002 HIVE to create a collection.

@hivedex-nft-fees is the pool for people who run nodes. Every node on the list is checked once a minute by the one at
nft-rpc.hivedex.exchange. `/v1/nodes` says how many of the last 7 days' checks each one passed: up, level with Hive and with
the same ledger. The pool is shared by hand with those that passed at least 95%. That isn't part of the rules nodes agree on.

## Changing the fees after launch

Add a rule to `fees` in `src/chain.rs` with a future block. Every node has to update before that block.
Never edit the rules already there, or nodes will disagree about the past.

## License

MIT or Apache-2.0, your choice, the same as HiveDEX.
