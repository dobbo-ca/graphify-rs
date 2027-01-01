# CI image: Rust runs here, in BuildKit on the GitHub-hosted runner, so the toolchain is pinned.
# Copied from dobbo-ca/deflate-rs ci/Dockerfile. Every tool is installed before `COPY . .`, so a
# new commit does not install it again.
FROM rust:1.99.1-bookworm AS toolchain
RUN rustup component add rustfmt clippy && rustup target add aarch64-unknown-linux-gnu
# ripgrep: the `callers` cross-check tests (cli_lookup, cli_lookup_review) run it.
# sqlite3: cli_history checks the `history export-sqlite` file with it.
RUN apt-get update && apt-get install -y --no-install-recommends ripgrep sqlite3 && rm -rf /var/lib/apt/lists/*
WORKDIR /src

# cargo-deny has its own stage: only `ci` runs it, so the other stages do not compile it. No
# registry cache mount: this stage runs in parallel with stages that write that cache.
FROM toolchain AS deny
RUN cargo install cargo-deny --locked --version ~0.18

FROM toolchain AS src
COPY . .

# The UCD files the table generator (crates/gostd-gen) reads, listed in ucd.files and checked
# against ucd.lock (sha256sum format). An empty ucd.lock skips the check (bootstrap only: the `ci`
# stage fails until the computed lock is committed). /ucd/ucd.lock is always the computed one.
FROM debian:bookworm-slim AS ucd
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /ucd
COPY crates/gostd-gen/ucd.files crates/gostd-gen/ucd.lock /ucdcfg/
RUN set -e; while read -r f; do mkdir -p "$(dirname "$f")"; \
      curl -fsSL --retry 3 -o "$f" "https://www.unicode.org/Public/${f%%/*}/ucd/${f#*/}"; \
    done < /ucdcfg/ucd.files \
    && if [ -s /ucdcfg/ucd.lock ]; then sha256sum -c /ucdcfg/ucd.lock; fi \
    && sha256sum $(cat /ucdcfg/ucd.files) > /ucd/ucd.lock && cat /ucd/ucd.lock

# The generated tables (exported by the `gen` job with outputs: type=local).
FROM src AS gen-build
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    --mount=type=bind,from=ucd,source=/ucd,target=/ucd \
    sh ci/fresh.sh && cargo run --locked --release -p gostd-gen -- /ucd /out && cp /ucd/ucd.lock /out/

FROM scratch AS gen
COPY --from=gen-build /out /

# The Go oracle (parity/go/oracle) and the Go test inputs. Go runs only here, never on a Mac.
# The modules are downloaded by name and checked against go.sum (a copy of graphify-go's), so a
# changed module fails the build.
FROM golang:1.27.4-bookworm AS go-mods
ENV GOTOOLCHAIN=local CGO_ENABLED=0 GOFLAGS=-mod=readonly
RUN go version | grep -q 'go1.27.4 '
WORKDIR /src/parity/go/oracle
COPY parity/go/oracle/go.mod parity/go/oracle/go.sum ./
RUN go mod download github.com/BurntSushi/toml golang.org/x/exp golang.org/x/text && go mod verify

# Test inputs too large to commit: RE2's exhaustive search tests (bz2 in the Go tree) and the
# toml-test suite vendored in BurntSushi/toml v1.4.0. The test stages bind-mount /gotest.
FROM go-mods AS testinputs
RUN apt-get update && apt-get install -y --no-install-recommends bzip2 && rm -rf /var/lib/apt/lists/*
RUN mkdir -p /gotest/regexp \
    && bunzip2 -c "$(go env GOROOT)/src/regexp/testdata/re2-exhaustive.txt.bz2" > /gotest/regexp/re2-exhaustive.txt \
    && cp -r "$(go list -m -f '{{.Dir}}' github.com/BurntSushi/toml)/internal/toml-test/tests" /gotest/toml-test \
    && chmod -R u+w /gotest && du -sh /gotest

FROM go-mods AS go-oracle
COPY parity/go/oracle ./
# The oracle must run with graphify-go's GODEBUG defaults (its go.mod says go 1.25.0): go.mod has
# `godebug default=go1.25`. Print the effective defaults and fail if net/url is not lenient.
RUN --mount=type=cache,target=/root/.cache/go-build go vet ./... && go build -o /out/oracle . \
    && echo "oracle DefaultGODEBUG: $(go list -f '{{.DefaultGODEBUG}}' .)" \
    && go list -f '{{.DefaultGODEBUG}}' . | tr ',' '\n' | grep -qx 'urlstrictcolons=0'

FROM go-oracle AS go-run
RUN /out/oracle -gen /inputs && /out/oracle /inputs /go-out \
    && echo "$(find /inputs -type f | wc -l) inputs, $(find /go-out -type f | wc -l) outputs"

# The checks run in the build, so a red check fails the build; a rerun of the same source is a
# BuildKit cache hit. `lint`, `ci` and `test-graphify` are three CI jobs, to keep each one short.
FROM src AS lint
# Build (go vet + go build) the Go oracle on every PR, so an oracle compile error shows on the PR.
# Running it against Rust (`parity`) stays a main-only stage; BuildKit builds this in parallel.
COPY --from=go-oracle /out/oracle /tmp/go-oracle-built
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    sh ci/fresh.sh && cargo clippy --locked --workspace --all-targets -- -D warnings
# aarch64-only code (NEON kernels, unsigned C char) is not compiled for x86_64, so lint it too.
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    sh ci/fresh.sh && cargo clippy --locked --workspace --all-targets --target aarch64-unknown-linux-gnu -- -D warnings

FROM src AS ci
# Informational: prints "sha_ni" if the CI host has SHA-NI, so the log shows whether the x86 SHA kernel can run here.
RUN grep -o -m1 -w sha_ni /proc/cpuinfo || true
RUN cargo fmt --all --check
# The committed UCD lock and tables must equal what the generator makes from the pinned files.
RUN --mount=type=bind,from=gen-build,source=/out,target=/gen \
    { cmp /gen/ucd.lock crates/gostd-gen/ucd.lock \
      && diff -r --exclude=mod.rs --exclude=ucd.lock /gen crates/gostd/src/tables; } \
    || { echo 'crates/gostd/src/tables or ucd.lock differ from the gostd-gen output: commit the gen job artifact'; exit 1; }
# No C in the build graph: the ban list in deny.toml.
COPY --from=deny /usr/local/cargo/bin/cargo-deny /usr/local/cargo/bin/
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    cargo deny --locked check
# TEST_SCOPE: ci.yml passes --exclude=graphify, whose tests its `test-graphify` job runs. Empty by
# default, so a build without it (a workflow from an older commit) still tests everything.
ARG TEST_SCOPE=
# /gotest holds the large Go test inputs (see the testinputs stage) and /ucd the pinned UCD files
# (NormalizationTest.txt); a test that needs one panics if GOSTD_GOTEST or GOSTD_UCD is not set.
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    --mount=type=bind,from=testinputs,source=/gotest,target=/gotest \
    --mount=type=bind,from=ucd,source=/ucd,target=/ucd \
    sh ci/fresh.sh && GOSTD_GOTEST=/gotest GOSTD_UCD=/ucd cargo test --locked --workspace $TEST_SCOPE
# The slow regexp exhaustive test (ignored by default) runs in release mode.
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    --mount=type=bind,from=testinputs,source=/gotest,target=/gotest \
    sh ci/fresh.sh && GOSTD_GOTEST=/gotest cargo test --locked --release -p gostd --test regexp_exhaustive -- --ignored
# The scalar SHA-256 tier on its own (GOSTD_SIMD=scalar), after the default run above.
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    sh ci/fresh.sh && { grep -o -m1 -w sha_ni /proc/cpuinfo || echo "cpu: no sha_ni"; } \
    && GOSTD_SIMD=scalar cargo test --locked -p gostd --test sha256_sha256 --test sha256_tiers

# The graphify tests, apart from `ci` to keep both jobs short. They need neither /gotest nor /ucd.
FROM src AS test-graphify
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    sh ci/fresh.sh && cargo test --locked -p graphify

# The full test suite on aarch64, natively: ci.yml runs this stage on an arm64 runner (#575:
# under qemu-user it ran out of memory, and timed tests failed).
FROM src AS arm64
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    --mount=type=bind,from=testinputs,source=/gotest,target=/gotest \
    --mount=type=bind,from=ucd,source=/ucd,target=/ucd \
    test "$(uname -m)" = aarch64 \
    && sh ci/fresh.sh && GOSTD_GOTEST=/gotest GOSTD_UCD=/ucd cargo test --locked --workspace
# The scalar SHA-256 tier on aarch64 (the default run above uses the ARMv8 tier).
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    sh ci/fresh.sh && GOSTD_SIMD=scalar cargo test --locked -p gostd --test sha256_sha256 --test sha256_tiers

# qemu-user and the aarch64 cross toolchain, for the parity-arm64 stage.
FROM toolchain AS qemu-tools
RUN apt-get update && apt-get install -y --no-install-recommends qemu-user gcc-aarch64-linux-gnu libc6-dev-arm64-cross \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="qemu-aarch64 -L /usr/aarch64-linux-gnu"

# gostd against the Go oracle: the two output trees must be equal. A difference is a Rust bug.
# The Go trees are rw bind mounts from go-run (as in deflate-rs: keyed by go-run's cache key, not by
# a hash of their content). Each oracle package declares the fewest outputs it may write (Go
# register call, Rust PKGS entry); both oracles fail below it, so the stage needs no shared count.
FROM src AS parity
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    --mount=type=bind,from=go-run,source=/inputs,target=/inputs,rw \
    --mount=type=bind,from=go-run,source=/go-out,target=/go-out,rw \
    sh ci/fresh.sh && cargo run --locked --release -p gostd --example oracle -- /inputs /rust-out \
    && sh ci/paritydiff.sh /go-out /rust-out \
    && GOSTD_SIMD=scalar cargo run --locked --release -p gostd --example oracle -- /inputs /rust-out-scalar \
    && sh ci/paritydiff.sh /go-out /rust-out-scalar \
    && rm -rf /rust-out /rust-out-scalar

# The same on aarch64 under qemu-user (the ARMv8 SHA-256 tier, unsigned char paths).
FROM qemu-tools AS parity-arm64
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    --mount=type=bind,from=go-run,source=/inputs,target=/inputs,rw \
    --mount=type=bind,from=go-run,source=/go-out,target=/go-out,rw \
    sh ci/fresh.sh && cargo run --locked --release -p gostd --target aarch64-unknown-linux-gnu --example oracle -- /inputs /arm-out \
    && sh ci/paritydiff.sh /go-out /arm-out \
    && GOSTD_SIMD=scalar cargo run --locked --release -p gostd --target aarch64-unknown-linux-gnu --example oracle -- /inputs /arm-out-scalar \
    && sh ci/paritydiff.sh /go-out /arm-out-scalar \
    && rm -rf /arm-out /arm-out-scalar

# Fuzzing (fuzz.yml): nightly and cargo-fuzz, with the targets built into the image. fuzz/ is its
# own workspace with its own Cargo.lock. The workflow runs it with `docker run`, so a BuildKit
# cache hit cannot skip the fuzzing.
FROM toolchain AS fuzz-tools
RUN rustup toolchain install nightly --profile minimal \
    && cargo install cargo-fuzz --locked --version 0.13.1

FROM fuzz-tools AS fuzz
COPY . .
RUN cargo +nightly fuzz build

# Benchmark (bench.yml): the oracle inputs and a corpus of Go source lines (the first 20,000 lines
# of net/http's .go files, UTF-8), read identically by both sides.
FROM go-oracle AS bench-data
RUN /out/oracle -gen /inputs \
    && find "$(go env GOROOT)/src/net/http" -maxdepth 1 -name '*.go' | sort | xargs cat | head -n 20000 > /corpus.txt \
    && wc -l /corpus.txt

# ---- graphify parity gate (plan Task 23; parity/graphify/README.md) -------------------------------

# The Go oracle binary: graphify-go v0.12.0 at its pinned commit, built with Go 1.27.4 on amd64 with
# GOAMD64=v1 (Go fuses multiply-add from v3, D-004) and graphify-go's own go.mod (go 1.25.0).
FROM golang:1.27.4-bookworm AS graphify-go
ENV GOTOOLCHAIN=local CGO_ENABLED=0 GOAMD64=v1 GOFLAGS=-mod=readonly
RUN go version | grep -q 'go1.27.4 ' && test "$(go env GOARCH)" = amd64
RUN git clone https://github.com/dobbo-ca/graphify-go /gg \
    && cd /gg && git checkout --detach 35fcd9e79624716b9d9372070055bad85a8ea779 \
    && test "$(git rev-parse HEAD)" = 35fcd9e79624716b9d9372070055bad85a8ea779 \
    && test "$(sed -n 3p go.mod)" = 'go 1.25.0'
WORKDIR /gg
RUN go mod download && go mod verify
RUN --mount=type=cache,target=/root/.cache/go-build go build -o /out/graphify ./cmd/graphify \
    && go version -m /out/graphify | tee /tmp/vm && grep -q 'GOAMD64=v1' /tmp/vm && grep -q 'CGO_ENABLED=0' /tmp/vm \
    && echo "graphify-go DefaultGODEBUG: $(go list -f '{{.DefaultGODEBUG}}' ./cmd/graphify)" \
    && go list -f '{{.DefaultGODEBUG}}' ./cmd/graphify | tr ',' '\n' | grep -qx 'urlstrictcolons=0'

# The Rust binary. opt-level 0: the gates compare output, not speed. The graphify crate at
# opt-level 1 took up to 210 s, which put the parity job over 5 minutes.
FROM src AS graphify-rs-bin
ENV CARGO_PROFILE_RELEASE_OPT_LEVEL=0
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    sh ci/fresh.sh && cargo build --locked --release -p graphify -p graphdiff \
    && mkdir -p /out && cp target/release/graphify target/release/graphdiff /out/

# The benchmark image (bench.yml): `sh parity/bench.sh` times the Go oracle against the Rust bench
# example, then graphify-go against graphify on the seven corpora of the P4 gate (#371). The script
# fetches those corpora when it runs: as layers they would be gigabytes of build cache.
# graphify is built with the `dist` profile, as release.yml builds what we ship. The parity stages
# keep the faster --release build of `graphify-rs-bin`.
FROM toolchain AS bench
RUN apt-get update && apt-get install -y --no-install-recommends time jq python3 && rm -rf /var/lib/apt/lists/*
COPY . .
COPY --from=go-oracle /out/oracle /usr/local/bin/oracle
COPY --from=bench-data /inputs /inputs
COPY --from=bench-data /corpus.txt /corpus.txt
COPY --from=graphify-go /out/graphify /usr/local/bin/graphify-go
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    sh ci/fresh.sh && cargo build --locked --release -p gostd --example bench \
    && cp target/release/examples/bench /usr/local/bin/bench \
    && cargo build --locked --profile dist -p graphify && cp target/dist/graphify /usr/local/bin/graphify

# The regression gate (bench.yml, parity/regress.sh): the dist build of the last release, BASE_SHA,
# against the dist build of this commit, on one runner. Both are built here with the same toolchain.
FROM toolchain AS regress-base
ARG BASE_SHA
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    mkdir /base && cd /base && git init -q \
    && git fetch -q --depth 1 https://github.com/dobbo-ca/graphify-rs "$BASE_SHA" \
    && git checkout -q FETCH_HEAD && test "$(git rev-parse HEAD)" = "$BASE_SHA" \
    && cargo build --locked --profile dist -p graphify && cp target/dist/graphify /usr/local/bin/graphify-base

FROM toolchain AS regress
RUN apt-get update && apt-get install -y --no-install-recommends time && rm -rf /var/lib/apt/lists/*
COPY . .
COPY --from=regress-base /usr/local/bin/graphify-base /usr/local/bin/graphify-base
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target,sharing=private \
    sh ci/fresh.sh && cargo build --locked --profile dist -p graphify && cp target/dist/graphify /usr/local/bin/graphify

# Corpora: one stage each, one RUN holding the URL and the full SHA, no repo file copied in, so
# the BuildKit cache key is the SHA alone.
FROM debian:bookworm-slim AS corpus-base
RUN apt-get update && apt-get install -y --no-install-recommends git ca-certificates \
    && rm -rf /var/lib/apt/lists/*

FROM corpus-base AS corpus-ggo
RUN mkdir /corpus && cd /corpus && git init -q \
    && git fetch -q --depth 1 https://github.com/dobbo-ca/graphify-go 35fcd9e79624716b9d9372070055bad85a8ea779 \
    && git checkout -q FETCH_HEAD && test "$(git rev-parse HEAD)" = 35fcd9e79624716b9d9372070055bad85a8ea779 \
    && rm -rf .git

FROM corpus-base AS corpus-ggo-testdata
RUN mkdir /r /corpus && cd /r && git init -q \
    && git fetch -q --depth 1 https://github.com/dobbo-ca/graphify-go 35fcd9e79624716b9d9372070055bad85a8ea779 \
    && git checkout -q FETCH_HEAD && test "$(git rev-parse HEAD)" = 35fcd9e79624716b9d9372070055bad85a8ea779 \
    && cp -R internal/extract/testdata/. /corpus/ && cd / && rm -rf /r

FROM corpus-base AS corpus-gositter
RUN mkdir /corpus && cd /corpus && git init -q \
    && git fetch -q --depth 1 https://github.com/dobbo-ca/gositter 7a27b3093a71a93449cf633355edb0a9e0e1add7 \
    && git checkout -q FETCH_HEAD && test "$(git rev-parse HEAD)" = 7a27b3093a71a93449cf633355edb0a9e0e1add7 \
    && rm -rf .git

FROM corpus-base AS corpus-upstream
RUN mkdir /r /corpus && cd /r && git init -q \
    && git fetch -q --depth 1 https://github.com/Graphify-Labs/graphify a8f97f18f086c7fe37afb8109d20d88971eea683 \
    && git checkout -q FETCH_HEAD && test "$(git rev-parse HEAD)" = a8f97f18f086c7fe37afb8109d20d88971eea683 \
    && mkdir /corpus/tests && cp -R tests/fixtures /corpus/tests/ && cp -R worked /corpus/ && cd / && rm -rf /r

FROM corpus-base AS corpus-curl
RUN mkdir /corpus && cd /corpus && git init -q \
    && git fetch -q --depth 1 https://github.com/curl/curl 75a2079d5c28debb2eaa848ca9430f1fe0d7844c \
    && git checkout -q FETCH_HEAD && test "$(git rev-parse HEAD)" = 75a2079d5c28debb2eaa848ca9430f1fe0d7844c \
    && rm -rf .git

FROM corpus-base AS corpus-redis
RUN mkdir /corpus && cd /corpus && git init -q \
    && git fetch -q --depth 1 https://github.com/redis/redis a0a6f23d997b024689ba157916837f493a593a34 \
    && git checkout -q FETCH_HEAD && test "$(git rev-parse HEAD)" = a0a6f23d997b024689ba157916837f493a593a34 \
    && rm -rf .git

# Three file names that are not valid UTF-8 (R3/D-008), with small valid contents.
FROM corpus-base AS corpus-nonutf8
RUN mkdir /corpus && cd /corpus \
    && printf 'def f():\n    return 1\n' > "$(printf '\377.py')" \
    && printf '# Title\n\nText.\n' > "$(printf 'a\342\202.md')" \
    && printf '{"a": 1}\n' > "$(printf '\355\240\200.json')"

# The corpora, filtered (parity/graphify/filter.sh): committed graphify-out, D-001/D-002 inputs, and
# every extension of a group not listed in groups.txt.
FROM debian:bookworm-slim AS graphify-corpus
RUN apt-get update && apt-get install -y --no-install-recommends jq && rm -rf /var/lib/apt/lists/*
COPY --from=corpus-ggo /corpus /corpus/ggo
COPY --from=corpus-ggo-testdata /corpus /corpus/ggo-testdata
COPY --from=corpus-gositter /corpus /corpus/gositter
COPY --from=corpus-upstream /corpus /corpus/upstream
COPY --from=corpus-curl /corpus /corpus/curl
COPY --from=corpus-redis /corpus /corpus/redis
COPY --from=corpus-nonutf8 /corpus /corpus/nonutf8
COPY parity/graphify/filter.sh parity/graphify/groups.txt parity/graphify/groups.map /filter/
RUN sh /filter/filter.sh /filter /corpus

# The same corpora with every group of groups.map enabled: code stays. Only committed graphify-out
# and the D-001/D-002 inputs (and the other filter.sh removals) go. For the upstream comparison, not
# the byte gate.
FROM debian:bookworm-slim AS graphify-corpus-full
RUN apt-get update && apt-get install -y --no-install-recommends jq && rm -rf /var/lib/apt/lists/*
COPY --from=corpus-ggo /corpus /corpus/ggo
COPY --from=corpus-ggo-testdata /corpus /corpus/ggo-testdata
COPY --from=corpus-gositter /corpus /corpus/gositter
COPY --from=corpus-upstream /corpus /corpus/upstream
COPY --from=corpus-curl /corpus /corpus/curl
COPY --from=corpus-redis /corpus /corpus/redis
COPY --from=corpus-nonutf8 /corpus /corpus/nonutf8
COPY parity/graphify/filter.sh parity/graphify/groups.map /filter/
RUN grep -v '^#' /filter/groups.map | awk '{print $2}' | sort -u > /filter/groups.txt \
    && sh /filter/filter.sh /filter /corpus

# One side of the gate: the binary at /usr/local/bin/graphify (os.Executable() is in hook scripts
# and outfp), the corpus at /corpus, then run.sh writes the transcripts to /out.
FROM debian:bookworm-slim AS gate-base
RUN apt-get update && apt-get install -y --no-install-recommends git && rm -rf /var/lib/apt/lists/*

# Both sides run every command line.
FROM gate-base AS gate-go
COPY --from=graphify-go /out/graphify /usr/local/bin/graphify
COPY --from=graphify-corpus /corpus /corpus
COPY parity/graphify /parity/graphify
RUN SIDE=go sh /parity/graphify/run.sh /out

FROM gate-base AS gate-rs
COPY --from=graphify-rs-bin /out/graphify /usr/local/bin/graphify
COPY --from=graphify-corpus /corpus /corpus
COPY parity/graphify /parity/graphify
RUN SIDE=rs sh /parity/graphify/run.sh /out

# What the `graphify-parity` job uploads as the artifact graphify-gate-go: Go's transcripts, per-corpus
# times and the corpus MANIFEST.
FROM scratch AS gate-go-export
COPY --from=gate-go /out /

# Go's tree against Rust's. A difference is a Rust bug unless a D-id
# in parity/DIVERGENCES.md covers it, and then the corpus or command list must avoid it.
FROM debian:bookworm-slim AS graphify-parity
COPY --from=gate-go /out /go
COPY --from=gate-rs /out /rs
COPY parity/graphify /parity/graphify
RUN sh /parity/graphify/compare.sh /go /rs

# ---- graphdiff and upstream stages (spec section 7; parity/README.md) ------------------------------

# The graph.json comparator (parity/graphdiff).
# graphdiff is built with graphify in graphify-rs-bin: two stages building at once raced on the
# shared /usr/local/cargo/git cache mount (config.lock: No such file or directory).
FROM graphify-rs-bin AS graphdiff-bin

# Go's graph.json against Rust's, per corpus, with the allowlist parity/graphdiff/allow.toml. Every
# difference must match a rule and every rule must match something.
FROM debian:bookworm-slim AS graphdiff
COPY --from=graphdiff-bin /out/graphdiff /usr/local/bin/graphdiff
COPY --from=gate-go /out /go
COPY --from=gate-rs /out /rs
COPY parity/graphdiff/allow.toml /allow.toml
RUN set -e; args=; for d in /go/corpus/*/; do c=$(basename "$d"); \
      args="$args $c /go/corpus/$c/graph.json /rs/corpus/$c/graph.json"; done; \
    echo "graphdiff /allow.toml$args"; graphdiff /allow.toml $args

# Upstream Python graphify 0.9.126, AST only (`graphify update <dir>` needs no LLM; it writes
# <dir>/graphify-out/graph.json), on the unfiltered-by-group corpora (graphify-corpus-full). A corpus
# it fails on is logged and skipped. nonutf8 is skipped: Python cannot walk those file names.
FROM python:3.12-slim-bookworm AS upstream-run
# robotframework: without it upstream extract_robot returns no nodes (D-484). tree-sitter-sql:
# upstream's optional `sql` extra, without it .sql files give no nodes (#314).
# tree-sitter-commonlisp: upstream's `commonlisp` extra (#314).
# tree-sitter-language-pack: upstream's `erlang` extra (#314); it also turns on upstream's R extractor.
# tree-sitter-solidity: upstream's `solidity` extra (#314).
RUN pip install --no-cache-dir graphifyy==0.9.126 robotframework==7.5.1 tree-sitter-sql==0.3.11 \
      tree-sitter-language-pack==0.11.0 tree-sitter-ocaml==0.26.0 tree-sitter-solidity==1.2.13 tree-sitter-vb-dotnet==0.3.0 tree-sitter-commonlisp==0.4.1 tree-sitter-dm==0.25.4
COPY --from=graphify-corpus-full /corpus /corpus
ENV GRAPHIFY_NO_TIPS=1
RUN mkdir /up; for d in /corpus/*/; do c=$(basename "$d"); [ "$c" = nonutf8 ] && continue; \
      ( cd "$d" && timeout 1500 graphify update . ) > "/up/$c.log" 2>&1 \
        && cp "$d/graphify-out/graph.json" "/up/$c.json" \
        || echo "upstream failed on $c: $(tail -3 "/up/$c.log")"; done

# The same command with graphify-rs on the same corpora (indented graph.json, as upstream writes it).
FROM gate-base AS upstream-rs
COPY --from=graphify-rs-bin /out/graphify /usr/local/bin/graphify
COPY --from=graphify-corpus-full /corpus /corpus
ENV GRAPHIFY_PRETTY_JSON=1
RUN mkdir /rsup; for d in /corpus/*/; do c=$(basename "$d"); [ "$c" = nonutf8 ] && continue; \
      ( cd "$d" && timeout 1500 graphify update . ) > "/rsup/$c.log" 2>&1 \
        && cp "$d/graphify-out/graph.json" "/rsup/$c.json" \
        || echo "rs failed on $c: $(tail -3 "/rsup/$c.log")"; done

# Upstream's graphs and logs alone. They do not depend on the PR: ci.yml's `upstream-py` job builds
# this and caches it, and `upstream` then passes it back as the build context `upstream-run`.
FROM scratch AS upstream-py-export
COPY --from=upstream-run /up /up

# Upstream against graphify-rs by (label, source_file). With parity/upstream-baseline.txt (the
# summary of an earlier run) it fails when a number grew; without it, it only records. README.md is
# a second source so the COPY still has one match while the baseline is absent.
FROM debian:bookworm-slim AS upstream-compare
COPY --from=graphdiff-bin /out/graphdiff /usr/local/bin/graphdiff
COPY --from=upstream-run /up /up
COPY --from=upstream-rs /rsup /rsup
COPY parity/README.md parity/upstream-baseline.tx[t] /baseline/
RUN set -e; args=; rc=0; miss=; for l in /up/*.log; do c=$(basename "$l" .log); \
      if [ -f "/up/$c.json" ] && [ -f "/rsup/$c.json" ]; then args="$args $c /up/$c.json /rsup/$c.json"; \
      else echo "== $c: no graph from upstream or rs (see the build log)" >> /summary.txt; \
        [ -f "/rsup/$c.json" ] || miss=1; fi; done; \
    b=; if [ -f /baseline/upstream-baseline.txt ]; then b="--baseline /baseline/upstream-baseline.txt"; \
      [ -z "$miss" ] || { echo "rs produced no graph for a corpus: fails against the baseline"; rc=1; }; \
      else echo "no parity/upstream-baseline.txt: recording, not gating"; fi; \
    graphdiff --upstream $b $args >> /summary.txt 2> /gate.txt || rc=1; echo $rc > /status; \
    cat /summary.txt /gate.txt

# What the `upstream` job uploads: the summary (artifact upstream-summary), and both graphs per
# corpus (upstream-graphs: up/<corpus>.json, rs/<corpus>.json) so a gap can be listed node by node.
FROM scratch AS upstream-export
COPY --from=upstream-compare /summary.txt /gate.txt /status /
COPY --from=upstream-run /up/*.json /up/
COPY --from=upstream-rs /rsup/*.json /rs/
