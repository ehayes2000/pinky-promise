# pinky-promise

Run your tests on your own machine and commit the evidence. CI then only asks whether there is a promise that the
tests passed for exactly this code, which takes well under a second and needs no toolchain.

## Use

Put the command that runs everything in `pinky.toml`, at the root of the repo:

```toml
command = "cargo test"

# Optional: record the first line these print, to help explain a promise that turns out wrong.
versions = ["rustc --version"]
```

```
pinky run            # run the command and, if it passes, write a promise
pinky run some_test  # pass extra arguments on; a partial run never makes a promise
pinky check [REV]    # exit 0 if the commit (default HEAD) has a promise, 1 if not, 2 on other errors
```

`pinky run` is meant to replace the bare command. Output, colours, input, Ctrl-C and the exit code all behave the
same, and what it writes stays small:

| Result                         | Effect                                                   |
| ------------------------------ | -------------------------------------------------------- |
| Passed, code has changed       | The new promise replaces the old one and is staged       |
| Passed, code already promised  | Nothing changes                                          |
| Failed, code has changed       | Nothing changes                                          |
| Failed, code already promised  | The promise is deleted                                   |
| Interrupted, or extra arguments | Nothing changes                                         |
| Files changed during the run   | No promise                                               |

## In CI

```yaml
- uses: actions/checkout@v4
  with:
    # By default this checks out the PR merged into its base, which nobody has tested.
    ref: ${{ github.event.pull_request.head.sha || github.sha }}
- run: pinky-promise check
```

Use the long name in CI. Most Linux systems already have an unrelated `pinky` from GNU coreutils, which would run
instead if this one weren't installed.

## Promises

A promise is a text file, `.pinky/<hash>.txt`, holding the command, when and where it ran, and its output. The hash
covers the path, mode and content of every file git doesn't ignore, apart from `.pinky` itself. Any change needs a new
run, but amending or rebasing without changing the files doesn't.

After two branches merge, both of their promises are there and neither covers the merged code. The next `pinky run`
replaces them.

Things to know:

- **Nothing stops anyone faking a promise.** Git history shows who committed it.
- **Output is committed.** Values of environment variables whose names end in `TOKEN`, `KEY`, `SECRET` or `PASSWORD`
  are redacted, but secrets the tests load some other way are not.
- **Ignored files and the environment aren't covered**, such as `.env` or a local database.
- **Lines are timestamped, wrapped at 80 bytes, and capped at 1 MB** (the start and end are kept). This keeps git from
  treating a new promise as a rename of the old one, which would make branches conflict. `src/transcript.rs` explains.
