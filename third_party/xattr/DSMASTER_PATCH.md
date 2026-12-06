# Patched `xattr 0.2.3`

Vendored verbatim from crates.io (MIT / Apache-2.0) with a single change in
`src/sys/mod.rs`: on Linux/Android `ENOATTR` is defined as `libc::ENODATA`, because
recent `libc` releases no longer export a Linux `ENOATTR` alias and `xattr 0.2.3`
(pulled in by `gpui -> gpui_http_client -> zed-async-tar`) fails to compile without it.

Wired up through `[patch.crates-io]` in the top-level `Cargo.toml`. Remove once GPUI
depends on `xattr >= 1`.
