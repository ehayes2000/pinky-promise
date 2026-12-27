# pinky-promise

Run tests locally


## Install

### Cargo

```
cargo install --locked --git https://github.com/ehayes2000/pinky-promise pinky-promise-cli
```

### Nix

```nix
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  inputs.pinky-promise.url = "github:ehayes2000/pinky-promise";

  outputs = { nixpkgs, pinky-promise, ... }: {
    devShells.aarch64-darwin.default = nixpkgs.legacyPackages.aarch64-darwin.mkShell {
      packages = [ pinky-promise.packages.aarch64-darwin.default ];
    };
  };
}
```

## Usage
```
pnky run cargo test  # run a command and, if it passes, write a promise
pnky check [REV]     # exit 0 if the commit (default HEAD) has a promise, 1 if not, 2 on other errors
```

## In CI

```yaml
- uses: actions/checkout@v4
  with:
    # By default this checks out the PR merged into its base, which nobody has tested.
    ref: ${{ github.event.pull_request.head.sha || github.sha }}
- run: cargo install --locked --git https://github.com/ehayes2000/pinky-promise pinky-promise-cli
- run: pnky check
```
