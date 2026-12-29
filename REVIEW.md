# For whoever checks the payment rules

Thank you for looking. The question is: **can anyone get an NFT, a collection or mint credits without paying the right
people the right amount, or lose money while following the steps?** Most of the code was written with an AI, so please don't
assume that anything is right because the tests pass. The same misunderstanding could be in both.

## Where to look

Nearly everything is in `src/chain.rs`. The rest is about reading blocks and answering questions.

| Function | What it decides |
|---|---|
| `apply_block` | Which operations in a Hive transaction belong together, and what goes into the fingerprint |
| `reserve`, `template_fee`, `buy_credits` | Whether a fee was paid, in full, in HIVE, to the right accounts |
| `hold` | A buyer's 3-minute turn to pay, and exactly who has to be paid what |
| `buy` | Whether every share is there, before the NFT moves |
| `use_credits` | Minting limits |
| `went_through` in `src/ledger.rs` | Whether HiveDEX really moved the tokens. Posting a transfer proves nothing by itself |
| `Price` in `src/ops.rs` | Reading prices, with each token's own number of decimals |

## What must always be true

1. An NFT changes owner only by its owner sending it, or by a buyer paying every share of the agreed price in one transaction.
2. One payment never counts for two things.
3. The seller can't change the price, unlist or send an NFT while someone has it reserved.
4. A refused action changes nothing at all.
5. For each collection: credits left + NFTs minted = 10,000 + credits bought.
6. Every node that reads the same blocks gets the same fingerprint, whatever is in them. Nothing in a block can crash a node.
7. Permanent fields, supply limits, royalties and closed minting only ever change in the direction the README says.

## Things worth trying

- Several payments, buyers or collections in one transaction, in any order
- Being the seller, creator, buyer and fee account at once. Nobody has to pay themselves, so shares are left out
- The last block of a reservation, and paying after it has run out
- Tokens with 0 or 8 decimals, the largest amounts, and amounts that don't divide evenly
- A token payment that HiveDEX refuses, or a node whose token ledger is behind
- Memos and JSON that almost look right: extra spaces, lower case, repeated keys, huge numbers

## Known, and by design

- Money sent with a wrong memo, or without a reservation, has already moved. The rules can't pull it back. They only record it.
- A late payment still counts if nobody else has reserved the NFT and the listing hasn't changed.
- Nodes read only irreversible blocks, and only when two Hive servers agree on them.

## Running it

`cargo test` runs everything with made-up blocks. `Sim` in `tests/chain.rs` is the quickest way to try an idea: one line for
each transaction, then ask who owns what. `tests/tokens.rs` does the same against HiveDEX's real token code.

The live test chain is at https://hivedex.exchange/nft. Please keep sales there small, because they use real HIVE.

If you find a way to take someone's money or NFT, please tell @pinkfloyd878 on Hive privately before posting about it.
