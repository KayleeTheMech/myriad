#!/bin/sh
# Stand-in classifier of the crawl tests: "ads" for a page with data-ad, and it dies on data-crash.
while read -r line; do
    case "$line" in
    *data-ad*) echo '{"labels":["ads","../x"]}' ;;
    *data-crash*) exit 1 ;;
    *) echo '{"labels":[]}' ;;
    esac
done
