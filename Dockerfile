# Oak's release build, and the checks each pull request must pass. Both run on
# the buildbox, a self-hosted build machine, not on the machine Oak is
# developed on:
# - every push to main builds the last stage (.github/workflows/build.yml), and
#   the files of /release, the binary and its icon, become the GitHub release
#   build-<commit>, which `scripts/install.sh --buildbox` installs;
# - every pull request builds the `check` stage (.github/workflows/check.yml):
#   the type check, clippy and the Rust tests. The release build skips it.
#
# The release holds two binaries: `oak`, the app, and `oak-daemon`, the same
# crate without its window (`--no-default-features`), built static for musl so
# that it runs on any x86_64 Linux host the app moves its daemon to, whatever
# its libc and with no GUI libraries.
#
# Both run on Oak's own BuildKit there, which caps its memory (4 GB) and CPUs
# (4: cargo runs that many jobs) and is killed first if the host runs out of
# memory. The cache mounts survive between builds and are shared by the two, so
# a build after the first only compiles Oak itself.
FROM rust:1-bookworm AS deps

RUN apt-get update \
 && apt-get install -y --no-install-recommends libwebkit2gtk-4.1-dev libxdo-dev libssl-dev librsvg2-dev musl-tools \
 && rm -rf /var/lib/apt/lists/* \
 && rustup target add x86_64-unknown-linux-musl
COPY --from=node:24-bookworm-slim /usr/local/bin/node /usr/local/bin/node
COPY --from=node:24-bookworm-slim /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx

WORKDIR /src
COPY package.json package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --no-audit --no-fund

# A pull request's checks. A failing one fails the build, and so the job.
FROM deps AS check
RUN rustup component add clippy
COPY . .
RUN npx tsc --noEmit
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/src-tauri/target \
    cd src-tauri \
 && cargo clippy --locked --all-targets -- -D warnings \
 && cargo clippy --locked --no-default-features --lib --bins -- -D warnings \
 && cargo test --locked --lib \
 && cargo build --locked --release --no-default-features --target x86_64-unknown-linux-musl --bin oak

FROM deps AS build
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/src-tauri/target \
    npx tauri build --no-bundle \
 && cargo build --locked --release --no-default-features --target x86_64-unknown-linux-musl --bin oak --manifest-path src-tauri/Cargo.toml \
 && mkdir -p /release \
 && cp src-tauri/target/release/oak /release/oak \
 && cp src-tauri/target/x86_64-unknown-linux-musl/release/oak /release/oak-daemon \
 && cp src-tauri/icons/128x128.png /release/oak.png \
 && cp icon.svg /release/oak.svg

# Only the release: buildbox publishes every file directly under /release, and
# adds SHA256SUMS.
FROM scratch
COPY --from=build /release /release
