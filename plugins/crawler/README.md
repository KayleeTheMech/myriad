# Crawler plugins

The crawler runs one classifier, named by `MYRIAD_CLASSIFIER`, which labels the pages it crawls. `classifier/` is
the example, in Rust. Settings: `docs/operator.md`, "Classifier and no-follow filters".

## Protocol

The program may be written in any language.

- It is one executable file, started without arguments; a script needs a `#!` line and the executable bit.
- It stays running. Per page it reads one line on stdin, `{"url":"…","html":"…"}`, and writes one line on stdout,
  `{"labels":["ads"]}`, then flushes. No labels is `{"labels":[]}`.
- Logs go to stderr.
- An answer is due within 30 s and holds at most 64 KiB; the first 16 labels that are filter names count.
- After a failure it is killed, the page stays unlabelled and the next page starts it again.

Its runtime must exist where the crawler runs: the crawler image has no Python,
and the systemd unit forbids writable and executable memory, which JIT compilers need.
