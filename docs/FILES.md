# File providers

`termera-domain::files::FileProvider` opens an owner-scoped directory reader or reads a bounded region of a file. Callers supply a `RequestContext` and a path assembled from validated filename components. The contract stays independent of the toolkit or protocol. [P15 / #13](https://github.com/sagehou/termera/issues/13)

## Local browsing

Open `termera_files::LocalFiles` with the owner and the absolute directory selected by the desktop user. The provider holds that directory open and resolves later operations relative to it. Listings distinguish symlinks from files and directories. The filesystem resolves links within the selected root and denies traversal outside it. Native filename bytes survive a listing and range read on filesystems that allow them.

The reader fetches at most 128 entries per request. It keeps a fetched page if the request is dropped or cancelled before delivery. If enumeration fails partway through a page, the reader delivers the entries it gathered and returns the error on the following call. Drop the reader to release its directory handle. Reopen it to refresh the current directory or recover from an enumeration error. Listings follow the filesystem's iteration order. A concurrent directory edit can affect later pages.

Read operations return up to 64 KiB from a regular file. File and directory requests run on a blocking worker with the caller's deadline and four concurrent worker slots per provider. Each provider admits eight open directory readers. A blocked filesystem call may finish after the requesting task returns.

## Local copy

`LocalFiles::copy_new_file` stages a regular file in 64 KiB chunks inside the destination directory. The caller can observe coalesced byte progress and cancel via the supplied token. The operation deletes staging data when a transfer fails or is cancelled. The destination becomes visible when the completed file is published with a hard link, which detects a competing creator. The destination filesystem must support hard links. On Unix the new file uses mode `0600`.

The local adapter builds on Linux, macOS and Windows, and the provider contract is available to Android. Android scoped storage, rename and delete, transfer queues, SFTP and native file-manager integration are subsequent P15 work. [Platform capability matrix](PLATFORM_CAPABILITIES.md)

## Dependency and verification

The adapter uses `cap-std` and `cap-primitives` 4.0.3 for handle-relative filesystem access. The upstream release supports Linux, macOS and Windows and offers MIT or Apache-2.0 licensing. Version 4.0.3 contains the upstream confinement fix. The OSV query on 2026-12-03 reported no advisory affecting the pinned versions. The Unix file opener reuses the workspace's `rustix` dependency to bound the effect of a path changing to a FIFO during a read. [cap-std release](https://docs.rs/crate/cap-std/4.0.3) · [OSV](https://osv.dev/)

```sh
cargo test --locked -p termera-domain -p termera-files
cargo clippy --locked -p termera-files --all-targets -- -D warnings
```

The tests cover component validation, cancellation and retry, directory pagination, regular-file ranges, cross-owner denial, containment of symlinks, and complete publication, cancellation and overwrite conflicts during local copies. GitHub Actions runs the desktop workspace matrix.
