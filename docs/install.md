---
description: Install Hushlog on Linux, macOS, or Windows using a release binary, Cargo, Homebrew, or Docker.
---

# Install

Hushlog ships as a single binary named `hushlog`.

The latest published release is `v0.1.0-alpha.3`. This is an alpha release: the tool works, but rule packs and command details may still change before `1.0`.

## Choose an install method

### Linux or macOS (installer script)

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/adenijiridwan43/Hushlog/releases/download/v0.1.0-alpha.3/hushlog-installer.sh | sh
```

### Windows (PowerShell installer)

```powershell
irm https://github.com/adenijiridwan43/Hushlog/releases/download/v0.1.0-alpha.3/hushlog-installer.ps1 | iex
```

### crates.io

```sh
cargo install hushlog --version 0.1.0-alpha.3
```

### Homebrew

```sh
brew install adenijiridwan43/tap/hushlog
```

### Docker

```sh
docker run --rm -i ghcr.io/adenijiridwan43/hushlog --help
```

Docker reads from stdin by default, so it fits naturally in a pipe:

```sh
some-command 2>&1 | docker run --rm -i ghcr.io/adenijiridwan43/hushlog
```

### Build from source

```sh
git clone https://github.com/adenijiridwan43/Hushlog.git
cd Hushlog
cargo build --release
```

The binary is:

- Linux/macOS: `./target/release/hushlog`
- Windows: `.\target\release\hushlog.exe`

You can run it by full path, or put it on your `PATH`.

## Verify the install

```sh
hushlog --version
```

Expected output:

```text
hushlog 0.1.0-alpha.3
```

If you built from source and did not add the binary to `PATH`, run it by path instead:

```sh
./target/release/hushlog --version
```

```powershell
.\target\release\hushlog.exe --version
```

## Next step

Once `hushlog --version` works, continue to [Quickstart](quickstart.md).
