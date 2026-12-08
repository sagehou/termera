# P21 settings, sync and localization evidence

The acceptance evidence for [#18](https://github.com/sagehou/termera/issues/18) is produced by hosted GitHub Actions runs on the draft pull request. Local compilation and test execution are intentionally not used in the delivering environment.

## Commands

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
python3 -B tools/check_locales.py
```

Focused suites:

```sh
cargo test --locked -p termera-settings
cargo test --locked -p termera-storage
cargo test --locked -p termera-storage --test configuration
cargo test --locked -p termera-sync
cargo test --locked -p termera-i18n
cargo test --locked -p termera-sync --test engine git_transport_commits_and_reads_revisions
```

Hosted transport fixtures:

```sh
TERMERA_WEBDAV_URL=http://127.0.0.1:8080/ \
  cargo test --locked -p termera-test-fixtures --test sync \
    webdav_revision_store_round_trips -- --ignored

cargo test --locked -p termera-test-fixtures --test sync \
  s3_revision_store_round_trips -- --ignored

cargo test --locked -p termera-test-fixtures --test ssh \
  interoperates_with_openssh_sftp_server -- --ignored
```

Web localization proof:

```sh
cd proofs/i18n-web
npm ci
npx playwright install --only-shell chromium
npm test
```

## Results

Run identifiers and outcomes are recorded here after the hosted checks finish. The acceptance list covers:

- Encrypted revisions and no plaintext profile or settings in remote files.
- Same-value conflicts reported without dropping the remote revision.
- Interrupted apply and interrupted upload resuming from the encrypted journal.
- Archive version 1 and version 2 compatibility, settings migration and credential-preserving replacement.
- Manifest-driven locale registration, configured per-message fallback, catalog validation, script/region matching and the Web runtime-switching proof.
