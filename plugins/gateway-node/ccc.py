#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request

API_URL = os.environ.get("CCC_API_URL", "https://api.media.ccc.de/public/events/search")


def fetch(q):
    params = urllib.parse.urlencode({"q": q})
    url = API_URL + "?" + params
    req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1"})
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8")).get("events", [])


def event_result(ev):
    slug = ev.get("slug") or ""
    url = "https://media.ccc.de/v/" + slug if slug else (ev.get("frontend_link") or ev.get("url") or "")
    conf = ev.get("conference_title")
    if not conf:
        date = ev.get("date") or ev.get("release_date") or ""
        conf = date[:4] if date else ""
    subtitle = ev.get("subtitle") or ""
    parts = ["media.ccc.de"]
    if conf:
        parts.append(conf)
    if subtitle:
        parts.append(subtitle)
    snippet = " \u00b7 ".join(parts)
    return {"title": (ev.get("title") or "").strip(), "url": url, "snippet": snippet}


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    results = []
    try:
        events = fetch(query)
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
    if not events and query.split():
        # per-word fallback, intersect by guid
        try:
            per_word = [fetch(w) for w in query.split()]
        except Exception as e:
            sys.stderr.write(str(e) + "\n")
            sys.exit(1)
        if per_word:
            guids = set(e.get("guid") for e in per_word[0])
            for lst in per_word[1:]:
                guids &= set(e.get("guid") for e in lst)
            events = [e for e in per_word[0] if e.get("guid") in guids]
    for ev in events:
        title = (ev.get("title") or "").strip()
        if not title:
            continue
        r = event_result(ev)
        if not r["url"]:
            continue
        results.append(r)
        if len(results) >= 100:
            break
    print(json.dumps({"results": results[:100]}))


if __name__ == "__main__":
    try:
        main()
    except SystemExit:
        raise
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
