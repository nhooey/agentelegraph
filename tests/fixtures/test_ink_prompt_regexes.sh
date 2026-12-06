#!/usr/bin/env bash
# Smoke check verifying numbered and unnumbered Ink trust/bypass selection prompt regexes.
set -euo pipefail

grep --quiet --extended-regexp '(❯|>)[[:space:]]*([0-9]+\.[[:space:]]*)?No, exit' <<<"❯ 1. No, exit"
grep --quiet --extended-regexp '(❯|>)[[:space:]]*([0-9]+\.[[:space:]]*)?Yes' <<<"❯ 1. Yes, I trust this folder"
grep --quiet --extended-regexp '(❯|>)[[:space:]]*([0-9]+\.[[:space:]]*)?Yes' <<<"> Yes, I trust this folder"
