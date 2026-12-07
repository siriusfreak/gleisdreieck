#!/bin/zsh
# usage: bench.sh <ws> <tag> <query args...>
ws=$1; tag=$2; shift 2
cd $ws
out=/tmp/gd-scale/out-$tag
s=$(python3 -c 'import time;print(time.time())')
bazel query "$@" > $out 2>/tmp/gd-scale/err-$tag
rc=$?
e=$(python3 -c 'import time;print(time.time())')
printf "%-28s rc=%s t=%6.2fs bytes=%11d lines=%8d\n" $tag $rc $(python3 -c "print($e-$s)") $(stat -f %z $out) $(wc -l < $out)
