#!/usr/bin/env bash
# Compares this node's NFT ledger with the one at hivedex.exchange, at the same Hive block.
set -u
mine=${MINE:-http://127.0.0.1:8095}
theirs=${THEIRS:-https://hivedex.exchange/api/nft/health}

field() { grep -oE "\"$1\":\"?[0-9a-f]+" | head -1 | grep -oE '[0-9a-f]+$'; }

answer=$(curl -s -m 15 "$theirs") # the site answers 503 with details while its node catches up
root=$(field state_root <<<"$answer")
# "synced_block" also appears inside "token_ledger", so take the one after it.
block=$(sed -E 's/"token_ledger":\{[^}]*\}//' <<<"$answer" | field synced_block)
if [ -z "$block" ] || [ -z "$root" ]; then echo "Couldn't reach $theirs. Try again in a minute."; exit 2; fi

for _ in $(seq 1 20); do
  ours=$(curl -s -m 5 "$mine/v1/state-root/$block" | field state_root)
  [ -n "$ours" ] && break
  sleep 3
done
if [ -z "$ours" ]; then
  echo "Your node hasn't reached block $block yet, or isn't running. Its status:"
  curl -s -m 5 "$mine/health" || echo "no answer from $mine"
  echo; exit 2
fi
echo "Hive block $block"
echo "hivedex.exchange: $root"
echo "your node:        $ours"
if [ "$ours" = "$root" ]; then echo "SAME"; else echo "DIFFERENT"; exit 1; fi
