# Gateway node plugins

Each script bridges one outside search source. The gateway node runs the plugins its register lists
(`config/gateway-curated.toml` or `config/gateway-open.toml`); the image holds the `*.py` files of this folder.

## Protocol

A plugin may be written in any language whose runtime the image has; the register gives its command.

- It is started once per query, reads `{"query":"…"}` on stdin and writes
  `{"results":[{"title":"…","url":"…","snippet":"…","language":"en"}]}` on stdout; `language` is optional.
- A non-zero exit, more than 1 MiB of output or the register's timeout drops the plugin's results.
