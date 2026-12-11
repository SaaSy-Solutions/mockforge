# Installation

MockForge can be installed through multiple methods depending on your needs and environment. Choose the installation method that best fits your workflow.

## Prerequisites

Before installing MockForge, ensure you have one of the following:

- **Rust toolchain** (for cargo installation or building from source)
- **Docker** (for containerized deployment)
- **A prebuilt binary** (Linux, macOS and Windows; see [Platform Support](#platform-support))

## Method 1: Cargo Install (Recommended)

The easiest way to install MockForge is through Cargo, Rust's package manager:

```bash
cargo install mockforge-cli
```

This installs the MockForge CLI globally on your system. After installation, you can verify it's working:

```bash
mockforge --version
```

### Updating

To update to the latest version:

```bash
cargo install mockforge-cli --force
```

## Method 2: Docker (Containerized)

MockForge is also available as a Docker image, which is ideal for:
- Isolated environments
- CI/CD pipelines
- Systems without Rust installed

### Pull the published image

Prebuilt `linux/amd64` images are published to GitHub Container Registry.
No authentication is needed to pull:

```bash
# Newest published build
docker pull ghcr.io/saasy-solutions/mockforge:latest

# A specific release
docker pull ghcr.io/saasy-solutions/mockforge:0.3.254
```

### Serve the demo specification

The one command the [homepage](https://mockforge.dev) shows: the newest published build, serving the demo specification the image ships with.

```bash
docker run --rm -p 3000:3000 ghcr.io/saasy-solutions/mockforge:latest serve --spec examples/openapi-demo.json --http-port 3000
```

```bash
curl http://localhost:3000/users
```

### Run with basic configuration

```bash
docker run -p 3000:3000 -p 3001:3001 -p 50051:50051 -p 9080:9080 \
  -e MOCKFORGE_ADMIN_ENABLED=true \
  -e MOCKFORGE_RESPONSE_TEMPLATE_EXPAND=true \
  ghcr.io/saasy-solutions/mockforge:latest
```

### Alternative: Docker Compose

For a complete setup with all services:

```bash
git clone https://github.com/SaaSy-Solutions/mockforge.git
cd mockforge
docker-compose up
```

### Build the image yourself

```bash
git clone https://github.com/SaaSy-Solutions/mockforge.git
cd mockforge
docker build -t mockforge .
```

## Method 3: Building from Source

For development or custom builds, you can build MockForge from source:

```bash
git clone https://github.com/SaaSy-Solutions/mockforge.git
cd mockforge
cargo build --release
```

The binary will be available at `target/release/mockforge`.

To install it system-wide after building:

```bash
cargo install --path crates/mockforge-cli
```

### Selecting CLI features from source

The standalone feature-build corrections in this section are unreleased. Use a
checkout containing those corrections; installed releases have their own feature
support and validation history.

Build only the CLI package and select the capabilities you need:

```bash
cargo build -p mockforge-cli --release --no-default-features --features ws
cargo build -p mockforge-cli --release --no-default-features --features http,recorder
```

`ws` and `grpc` provide their own listeners. `graphql`, `admin`, and automatic
`tunnel` startup depend on the main HTTP listener, so those features enable
`http`. Scenario packs include VBR entity definitions, so `scenarios` enables
`vbr`. Recorder-backed commands require `recorder`; the common command parser
remains available and reports a missing feature before creating a recording
database or output file. HTTP-only and admin-only runtime state is initialized
only when its feature is compiled.

Startup validates explicitly requested capabilities before opening listeners.
A protocol-only build checks the ports it can actually listen on. Default builds
retain their existing command set; a minimal build supports the remaining
utilities without silently starting unavailable servers.

## Verification

After installation, verify MockForge is working:

```bash
# Check version
mockforge --version

# View help
mockforge --help

# Start with example configuration
mockforge serve --spec examples/openapi-demo.json --http-port 3000
```

## Platform Support

MockForge supports:
- **Linux** (x86_64, aarch64)
- **macOS** (x86_64, aarch64)
- **Windows** (x86_64)
- **Docker** (any platform with Docker support)

### Linux and macOS install path

Every release ships a prebuilt binary for each of these platforms as a
release asset on the [GitHub releases page](https://github.com/SaaSy-Solutions/mockforge/releases):

| Platform | Asset |
| --- | --- |
| Linux x86_64 | `mockforge-<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux aarch64 | `mockforge-<version>-aarch64-unknown-linux-gnu.tar.gz` |
| macOS Intel | `mockforge-<version>-x86_64-apple-darwin.tar.gz` |
| macOS Apple Silicon | `mockforge-<version>-aarch64-apple-darwin.tar.gz` |

Each archive holds `mockforge` and `README.md`, and has a `.sha256` file
beside it. Unpack the one for your platform and put `mockforge` on your
`PATH`:

```bash
tar -xzf mockforge-<version>-x86_64-unknown-linux-gnu.tar.gz
sudo install mockforge /usr/local/bin/
mockforge --version
```

The Linux archives need glibc 2.17 or newer, so they start on any release of
RHEL, Amazon Linux, Ubuntu or Debian that is still supported. Alpine Linux
has no glibc, so they do not start there.
The macOS archives are not signed by Apple. One downloaded with a browser
carries the download mark that blocks an unsigned binary; remove it with
`xattr -d com.apple.quarantine mockforge`.

### Windows install path

Every release ships a prebuilt `mockforge-<version>-x86_64-pc-windows-msvc.zip`
asset on the [GitHub releases page](https://github.com/SaaSy-Solutions/mockforge/releases).
Download it, unzip `mockforge.exe` into a directory on `%PATH%`, and
`mockforge --version` works with no Rust toolchain or Visual Studio Build
Tools installed. When release signing secrets are configured the binary is
signed via Azure Trusted Signing, so SmartScreen does not warn on first
run; unsigned builds may show the standard "unknown publisher" prompt.

If you prefer building from source:

1. Install [Rustup](https://rustup.rs/) (the standard Rust installer for
   Windows). Pick the default `x86_64-pc-windows-msvc` toolchain when
   prompted; if you do not already have the Visual Studio Build Tools,
   Rustup will offer to download them.
2. Open **PowerShell** (or `cmd`) and install:

   ```powershell
   cargo install mockforge-cli --locked
   ```

3. The binary lands at `%USERPROFILE%\.cargo\bin\mockforge.exe`, which
   `cargo` already added to `%PATH%`. Verify:

   ```powershell
   mockforge --version
   ```

`--locked` pins the `Cargo.lock` shipped on crates.io, which avoids
build breaks from later dependency drift.

If you would rather not compile locally, the Docker image runs on
Windows under Docker Desktop / WSL2:

```powershell
docker run --rm -p 3000:3000 -v ${PWD}:/work ghcr.io/saasy-solutions/mockforge:latest serve --spec /work/api.yaml --http-port 3000
```

We track first-class signed Windows binaries (no compile step,
auto-update) at [#884](https://github.com/SaaSy-Solutions/mockforge/issues/884);
contributions welcome.

## Troubleshooting Installation

### Cargo installation fails

If `cargo install` fails, ensure you have Rust installed:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source $HOME/.cargo/env
```

### Docker permission issues

If Docker commands fail with permission errors:

```bash
# Add user to docker group (Linux)
sudo usermod -aG docker $USER
# Log out and back in for changes to take effect
```

### Port conflicts

If default ports (3000, 3001, 9080, 50051) are in use:

```bash
# Check what's using the ports
lsof -i :3000
lsof -i :3001

# Kill conflicting processes or use different ports
mockforge serve --http-port 3001 --ws-port 3002 --admin-port 8081
```

## Next Steps

Once installed, proceed to the [Quick Start](quick-start.md) guide to create your first mock server, or read about [Basic Concepts](concepts.md) to understand how MockForge works.
