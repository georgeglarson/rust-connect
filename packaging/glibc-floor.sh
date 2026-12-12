#!/bin/bash
# Print the oldest glibc a binary starts on, read from the versions it asks
# the loader for.
set -euo pipefail

needs=$(LC_ALL=C readelf -VW "$1" | sed -n '/^Version needs section/,$p')
{
    grep -o 'GLIBC_[0-9][0-9.]*' <<<"$needs" | sed 's/GLIBC_//'
    # Packed relocations: a requirement without a number, met since 2.36.
    if grep -q 'GLIBC_ABI_DT_RELR' <<<"$needs"; then echo 2.36; fi
} | sort -Vu | tail -1 | grep .
