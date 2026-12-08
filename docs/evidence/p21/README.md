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

All checks below ran on pull request [#73](https://github.com/sagehou/termera/pull/73) at commit `9dfb639`.

| Check | Run | Result |
|---|---|---|
| Rust workspace format, Clippy, tests (Linux) | [48107783348](https://github.com/sagehou/termera/actions/runs/48107783348) | success |
| Rust workspace tests (Windows, macOS) | [48107783348](https://github.com/sagehou/termera/actions/runs/48107783348) | success |
| Android ARM64 compilation | [48107783348](https://github.com/sagehou/termera/actions/runs/48107783348) | success |
| Sync/settings contracts and compatibility | [48107783634](https://github.com/sagehou/termera/actions/runs/48107783634) | success |
| WebDAV revision transport (WsgiDAV) | [48107783634](https://github.com/sagehou/termera/actions/runs/48107783634) | success |
| S3 revision transport (MinIO over loopback TLS) | [48107783634](https://github.com/sagehou/termera/actions/runs/48107783634) | success |
| SFTP revision transport (OpenSSH) | [48107783634](https://github.com/sagehou/termera/actions/runs/48107783634) | success |
| Locale proofs (Slint and Svelte switching) | [48107783638](https://github.com/sagehou/termera/actions/runs/48107783638) | success |
| Web proof | [48107783681](https://github.com/sagehou/termera/actions/runs/48107783681) | success |
| Native shell (Linux, Windows, macOS, Android ARM64) | [48107783464](https://github.com/sagehou/termera/actions/runs/48107783464) | success |
| Host operations (workspace format and boundary checks) | [48107783446](https://github.com/sagehou/termera/actions/runs/48107783446) | success |

The acceptance list is covered by the passing suites:

- Encrypted revisions and no plaintext profile or settings in remote files: `publishes_encrypted_revisions_and_adopts_them_on_another_device` and `encrypted_journal_survives_a_restart`.
- Same-value conflicts reported without dropping the remote revision: `conflicting_edits_are_reported_and_keep_local_data` and `three_way_merge_reports_same_value_conflicts_and_keeps_local`.
- Interrupted apply and interrupted upload resuming from the encrypted journal: `an_interrupted_upload_resumes_without_duplicating_or_losing_changes` and `a_wrong_passphrase_is_reported`.
- Archive version 1 and 2 compatibility, settings migration and credential-preserving replacement: `configuration` storage tests, `settings_round_trip_and_follow_the_archive`, `legacy_archives_keep_current_settings` and `merged_archive_replaces_state_and_preserves_credential_references`.
- Manifest-driven locale registration, configured per-message fallback, catalog validation, script/region matching and runtime switching: `termera-i18n` tests, `tools/check_locales.py`, the shared matching cases, Locale proofs and Web proof.
