# PrivChat Messenger — native libraries

The native libraries of **PrivChat Messenger** (<https://privchat.wiki>): end-to-end encrypted,
peer-to-peer messaging over Tor, with no accounts.

| folder | what it is | language |
|---|---|---|
| `arti-jni/` | the bridge to Tor (arti) | Rust |
| `cripto/` | cryptographic primitives for the iPhone app | Rust |
| `ble-jni/` | Bluetooth LE on the desktop | Rust |
| `camara-jni/` | camera on the desktop | Rust |
| `codec2-jni/` | Codec2 voice for the radio mesh | Rust |
| `monero-jni/` | the Monero wallet bridge | C++ |
| `voz-jni/` | speech recognition bridge | C++ |
| `habla-jni/` | speech synthesis bridge | C++ |
| `traductor-jni/` | on-device translation bridge | C++ |

Each Rust crate carries its `Cargo.toml` and `Cargo.lock`, which state exactly
which third-party crates are compiled in. `arti-jni/lyrebird-ios/` is the
wrapper compiled together with the pluggable transports on the iPhone;
`habla-jni/parchear.py` and `traductor-jni/parchear.sh` are the patches applied
to third-party code that goes into the binaries.

This snapshot corresponds to **Android 2.36.1 (build 109), desktop 1.28.0, iPhone 1.6.1 (55) and PrivChat Live 1.28.0**.

## The other repositories

- `privchat-core` — the shared core, for every platform: cryptography, protocol, storage, transports
- `privchat-android` — the Android app
- `privchat-desktop` — the desktop app (Windows, Linux, macOS) and the interface, which the iPhone app also uses
- `privchat-ios` — the iPhone app shell (Swift entry point, screen-sharing extension, resources)
- `privchat-bot` — the bot daemon
- `privchat-live` — PrivChat Live, the bootable USB system

Every repository keeps the paths of the single source tree they come from, so
they can be laid over one another.

## What is not here

These repositories are published so that the code can be **read and
audited**. They contain the code that ends up in the published binaries and
nothing else: no tests, no build or packaging scripts, no signing material, no
internal documents. Each is a snapshot published with every release, without
development history.

Comments are written in Spanish.

## Licence

Copyright © SecureAudit. Developed by David Fdez Segoviano.

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [`LICENSE`](LICENSE).

Third-party components keep their own licences; the full notice is shipped
inside each app.

The name "PrivChat Messenger" and the logo are not covered by that licence.

## Security

See [`SECURITY.md`](SECURITY.md).
