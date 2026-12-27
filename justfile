test:
    cargo run --quiet -- run sh -c '\
        cargo fmt --all --check && \
        cargo clippy --all-targets --locked -- -D warnings && \
        cargo test --locked'
