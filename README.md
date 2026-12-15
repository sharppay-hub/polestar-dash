# Polestar Dash

An unofficial Android dashboard for a Polestar 3, written entirely in Rust
(UI with [egui](https://github.com/emilk/egui), networking with reqwest + tokio).

It shows:

- **Traction battery**: charge %, range, charging state, power and time to full
- **12V battery**: OK / LOW, with a red warning banner when the car reports it low
- **Tire pressure**: all four tires in psi or kPa, coloured by the car's own TPMS warning
- **Warnings banner**: 12V low, tire warnings, brake or washer fluid low, and a
  traction-battery threshold you set (default 20 %)
- Next service due

It signs in with your **Polestar ID** (the same account as the Polestar app)
and reads the same cloud data the official app reads. It never talks to the
car directly. Your password is sent only to Polestar ID and is not stored;
only a sign-in token is saved, in the app's private storage.

> **Unofficial.** The Polestar endpoints used here are reverse-engineered by the
> community project
> [kildahldev/unofficial-polestar-api](https://github.com/kildahldev/unofficial-polestar-api)
> and can change without notice. Not affiliated with Polestar or Volvo Cars.

## What isn't possible

- **12V charge level (%)**: Polestar's cloud only sends a low-voltage *warning*
  flag, not a voltage or percentage, so the app shows OK / LOW.
- **Mirror dip when reversing**: there's no remote command for mirrors in
  Polestar's API. The car does this on its own: turn on the "tilt wing
  mirrors when reversing" setting in the mirror settings on the
  centre display.

## Get the APK (no Android tools needed on your PC)

1. Create a GitHub repository and push this folder to it.
2. The **Build Android APK** workflow runs automatically (Actions tab).
3. When it's green, open the run, download **PolestarDash-apk**, unzip it and copy
   `PolestarDash.apk` to your phone.
4. On the phone, open the APK and allow "Install unknown apps" for your file
   manager when asked.

## Build locally

Requirements: Rust, Android SDK + NDK, Java (for the debug signing key).

```sh
rustup target add aarch64-linux-android
cargo install cargo-apk
export ANDROID_HOME=~/Android/Sdk
export ANDROID_NDK_ROOT=$ANDROID_HOME/ndk/<version>
cargo apk run --release --lib      # builds, installs over USB (adb) and launches
```

Desktop version for quick testing (same UI and data):

```sh
cargo run
POLESTAR_DEMO=1 cargo run   # sample data, no sign-in
```

## Layout

| File | What it does |
|---|---|
| `src/api/auth.rs` | Polestar ID login (OIDC + PKCE) and token refresh |
| `src/api/mod.rs` | Finds the account's gRPC host, lists cars, reads battery + health |
| `src/api/proto.rs` | Minimal protobuf decoder, so no `.proto` files are needed |
| `src/worker.rs` | Background thread: networking, token storage, auto-refresh every 10 min |
| `src/app.rs` | The dashboard UI |
| `src/lib.rs` | Android entry point (`android_main`) |

## Troubleshooting

- **"asked for an extra step"** during sign-in: Polestar ID wants a one-time code.
  Sign in once at polestar.com with the same account, then retry in the app.
- **Tire pressures show "–"**: the car hasn't uploaded TPMS values yet. Drive it
  briefly and refresh.
- **Logs**: `adb logcat | grep -i polestar`
