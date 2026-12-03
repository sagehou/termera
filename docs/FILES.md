# File providers

`termera-domain::files::FileProvider` opens an owner-scoped directory reader or reads a bounded region of a file. Callers supply a `RequestContext` and a path assembled from validated filename components. The contract stays independent of the toolkit or protocol. [P15 / #13](https://github.com/sagehou/termera/issues/13)

## Local browsing

Open `termera_files::LocalFiles` with the owner and the absolute directory selected by the desktop user. The provider holds that directory open and resolves later operations relative to it. Listings distinguish symlinks from files and directories. The filesystem resolves links within the selected root and denies traversal outside it. Native filename bytes survive a listing and range read on filesystems that allow them.

The reader fetches at most 128 entries per request. It keeps a fetched page if the request is dropped or cancelled before delivery. If enumeration fails partway through a page, the reader delivers the entries it gathered and returns the error on the following call. Drop the reader to release its directory handle. Reopen it to refresh the current directory or recover from an enumeration error. Listings follow the filesystem's iteration order. A concurrent directory edit can affect later pages.

Read operations return up to 64 KiB from a regular file. File and directory requests run on a blocking worker with the caller's deadline and four concurrent worker slots per provider. Each provider admits eight open directory readers. A blocked filesystem call may finish after the requesting task returns.

## Local copy

`LocalFiles::copy_new_file` stages a regular file in 64 KiB chunks inside the destination directory. The caller can observe coalesced byte progress and cancel via the supplied token. The operation deletes staging data when a transfer fails or is cancelled. The destination becomes visible when the completed file is published with a hard link, which detects a competing creator. The destination filesystem must support hard links. On Unix the new file uses mode `0600`.

The local adapter builds on Linux, macOS and Windows. The provider contract is available to Android. Android scoped storage, rename and delete, and the transfer queue remain P15 work. [Platform capability matrix](PLATFORM_CAPABILITIES.md)

## SFTP browsing and downloads

`termera_protocols::ssh::SftpFiles` uses the registered SSH provider, its owner-scoped credentials, and the same host key and jump policy as a terminal connection. It negotiates SFTP v3 and opens a single remote directory reader or regular-file reader per connection. The account's initial directory supplies the path origin. The server and remote account enforce access and symlink permissions.

The provider admits up to eight concurrent remote operations or open readers. Replies are capped at 256 KiB. Directory pages return up to 128 entries. Dropping a pending page request preserves its outstanding reply for the next call, and dropping the reader or cancelling the provider releases the SSH route. Each SFTP operation has a five-second response limit and also observes the caller's deadline.

Use `open_read` for repeated range reads through the same handle. The adapter preserves raw filename bytes on Unix. It omits names that cannot be represented as safe path components on the current platform. A file with a known size can be downloaded through `LocalFiles::receive_new_file`. It stages the bytes using the same publication method as local copy, confirms the expected byte count, and discards the staging file on a premature EOF or cancellation. SFTP uploads, remote mutations, and transfer resume remain P15 work.

## Dependency and verification

The adapter uses `cap-std` and `cap-primitives` 4.0.3 for handle-relative filesystem access. The upstream release supports Linux, macOS and Windows and offers MIT or Apache-2.0 licensing. Version 4.0.3 contains the upstream confinement fix. The OSV query on 2026-12-03 reported no advisory affecting the pinned versions. The Unix file opener reuses the workspace's `rustix` dependency to bound the effect of a path changing to a FIFO during a read. [cap-std release](https://docs.rs/crate/cap-std/4.0.3) · [OSV](https://osv.dev/)

`russh-sftp` 4.0.0 is Apache-2.0 licensed and was released on 2026-11-21. It uses Tokio on Linux, macOS, Windows and Android. Termera uses its packet limits, binary names and offset operations with the existing SSH transport. The OSV query on 2026-12-03 returned no advisory affecting the locked SFTP dependency or its newly introduced dependencies. [SFTP crate release](https://crates.io/crates/russh-sftp/4.0.0) · [OSV](https://osv.dev/)

```sh
cargo test --locked -p termera-domain -p termera-files
cargo test --locked -p termera-test-fixtures --test ssh sftp_pages_and_ranges
cargo clippy --locked -p termera-files --all-targets -- -D warnings
```

The tests cover component validation, cancellation and retry, directory pagination, regular-file ranges, cross-owner denial, containment of symlinks, and complete publication, cancellation and overwrite conflicts during local copies. A loopback SSH peer exercises host trust, binary SFTP transfers and a 2 MiB download into a disposable local root. Linux CI also runs an independent OpenSSH SFTP server to verify a round trip for a raw filename. Its executable defaults to `/usr/lib/openssh/sftp-server`. Set `TERMERA_OPENSSH_SFTP_SERVER` to override that path when running `cargo test --locked -p termera-test-fixtures --test ssh interoperates_with_openssh_sftp_server -- --ignored`.
