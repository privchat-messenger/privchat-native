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
wrapper compiled together with the pluggable transports on the iPhone.

Each folder has its build scripts (`build-linux.sh`, `construir-android.sh`,
`construir-windows.sh`, `construir-apple.sh`…), and the C++ ones a small test
program in `pruebas/`. `get-third-party.sh` fetches whisper.cpp,
bergamot-translator, sherpa-onnx and Monero at the pinned commits;
`habla-jni/parchear.py` and `traductor-jni/parchear.sh` are the patches applied
to them.

This snapshot corresponds to **Android 2.36.2 (build 110), desktop 1.28.0, iPhone 1.6.1 (55) and PrivChat Live 1.28.0**.

## Build it

The build lives in `privchat-core`:

```bash
git clone https://codeberg.org/privchat-messenger/privchat-core PrivChat
cd PrivChat
./get-sources.sh all
```

`get-sources.sh` lays the other repositories over it, each in its own place in
the source tree. [`BUILDING.md`](https://codeberg.org/privchat-messenger/privchat-core/src/branch/main/BUILDING.md)
has the steps for each platform, the native libraries and the tests.

## The other repositories

- `privchat-core` — the shared core for every platform (cryptography, protocol, storage, transports) and the build itself
- `privchat-android` — the Android app
- `privchat-desktop` — the desktop app (Windows, Linux, macOS) and the interface, which the iPhone app also uses
- `privchat-ios` — the iPhone app shell (Swift entry point, screen-sharing extension, resources, Xcode project)
- `privchat-bot` — the bot daemon
- `privchat-live` — PrivChat Live, the bootable USB system

Every repository gets one snapshot per release. Comments and names in the code
are in Spanish.

## Documentation

- [Architecture](https://codeberg.org/privchat-messenger/privchat-core/src/branch/main/docs/ARCHITECTURE.md)
- [Protocol](https://codeberg.org/privchat-messenger/privchat-core/src/branch/main/docs/PROTOCOL.md)
- [How to contribute](CONTRIBUTING.md)
- [Security policy](SECURITY.md)

## Licence

Copyright © SecureAudit. Developed by David Fdez Segoviano.

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [`LICENSE`](LICENSE).

Third-party components keep their own licences; the full notice is shipped
inside each app.

The name "PrivChat Messenger" and the logo are not covered by that licence. If
you distribute a modified version, give it another name and icon.
