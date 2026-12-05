# File providers

`termera-domain::files::FileProvider` opens an owner-scoped directory reader or reads a bounded region of a file. Callers supply a `RequestContext` and a path assembled from validated filename components. The contract stays independent of the toolkit or protocol. [P15 / #13](https://github.com/sagehou/termera/issues/13)

## Local browsing

Open `termera_files::LocalFiles` with the owner and the absolute directory selected by the desktop user. The provider holds that directory open and resolves later operations relative to it. Listings distinguish symlinks from files and directories. The filesystem resolves links within the selected root and denies traversal outside it. Native filename bytes survive a listing and range read on filesystems that allow them.

The reader fetches at most 128 entries per request. It keeps a fetched page if the request is dropped or cancelled before delivery. If enumeration fails partway through a page, the reader delivers the entries it gathered and returns the error on the following call. Drop the reader to release its directory handle. Reopen it to refresh the current directory or recover from an enumeration error. Listings follow the filesystem's iteration order. A concurrent directory edit can affect later pages.

Read operations return up to 64 KiB from a regular file. File and directory requests run on a blocking worker with the caller's deadline and four concurrent worker slots per provider. Each provider admits eight open directory and file readers in total. Use `open_read` to keep a file handle across successive reads even if the pathname changes. A blocked filesystem call may finish after the requesting task returns.

## Local changes and copy

`LocalFiles::copy_new_file` stages a regular file in 64 KiB chunks inside the destination directory. The caller can observe coalesced byte progress and cancel via the supplied token. The operation deletes staging data when a transfer fails or is cancelled. The destination becomes visible when the completed file is published with a hard link, which detects a competing creator. The destination filesystem must support hard links. On Unix the new file uses mode `0600`.

The local adapter builds on Linux, macOS and Windows. It creates individual directories, removes files and removes empty directories relative to the selected root. On Linux and macOS, `rename_new` uses the filesystem's atomic no-overwrite operation through the opened parent directories. Unix directory creation uses mode `0700`. The desktop shell queues local copies and supports cancellation and retry. [Platform capability matrix](PLATFORM_CAPABILITIES.md)

## Android scoped browsing

Native Files opens the Android system folder picker through the Storage Access Framework. A selection grants access to one document tree for the current activity. Choose the folder again after restarting Termera. Android enforces the tree boundary. The app uses provider document IDs for navigation and keeps display names separate, so duplicates do not select the wrong document. [Android document trees](https://developer.android.com/training/data-storage/shared/documents-files#grant-access-directory)

The read-only workspace lists up to 128 documents per page, retains the latest 4,096 entries and previews plain UTF-8 text up to 64 KiB. Directory changes made by a provider between pages can affect the results. Termera runs content-provider calls off the UI thread, releases each cursor or input stream, and signals cancellation after a 15-second deadline or when the app closes. Providers can take longer to finish a blocked read. [Android Files](NATIVE_SHELL.md#files)

## SFTP browsing, transfers and changes

`termera_protocols::ssh::SftpFiles` uses the registered SSH provider, its owner-scoped credentials, and the same host key and jump policy as a terminal connection. It negotiates SFTP v3 and opens a single remote directory reader or regular-file reader per connection. The account's initial directory supplies the path origin. The server and remote account enforce access and symlink permissions.

The provider admits up to eight concurrent remote operations or open readers. Replies are capped at 256 KiB. Directory pages return up to 128 entries. Dropping a pending page request preserves its outstanding reply for the next call, and dropping the reader or cancelling the provider releases the SSH route. Each SFTP operation has a five-second response limit and also observes the caller's deadline.

Use `open_read` for repeated range reads through the same handle. The adapter preserves raw filename bytes on Unix. It omits names that cannot be represented as safe path components on the current platform. A file with a known size can be downloaded through `LocalFiles::receive_new_file`. It stages the bytes using the same publication method as local copy, confirms the expected byte count, and discards the staging file on a premature EOF or cancellation. The local adapter also enforces its deadline while waiting for the source to respond.

`upload_new_file` transfers 32 KiB chunks to a temporary sibling at mode `0600`. It publishes the complete file with the OpenSSH `hardlink@openssh.com` extension, which rejects an existing destination. Servers that omit that extension report the upload as unsupported. When the server advertises `fsync@openssh.com`, the client flushes the staged bytes before publication. Cancellation discards the staged name while the connection is usable. The adapter also schedules bounded cleanup if the caller drops an active upload. If the connection fails during an in-flight mutation, check the remote directory for the final result and any remaining staging file before retrying.

The adapter supports directory creation, SFTP v3 rename, file removal and empty-directory removal. Rename relies on the server honoring the SFTP v3 no-overwrite contract. Remote filesystem permissions are enforced by the server.

The desktop Files pane connects to one saved SSH profile at a time. Uploads and downloads share the local copy queue. The desktop pane exposes directory creation, single-entry rename, and confirmed deletion of one or more entries. It uses the same non-recursive operations for single and batch deletion. Use the native connections list to select the SFTP endpoint and supply verified host trust for a new endpoint. [Native file workspace](NATIVE_SHELL.md#files)

## FTP and explicit FTPS

`termera_protocols::ftp::FtpFiles` implements the `FileProvider` and `FileReader` contracts for one validated `FtpEndpoint` and `FtpAccount`. The account references a password through the owner-scoped `SecretStore`; the provider never keeps the password after login. [P15 / #13](https://github.com/sagehou/termera/issues/13)

Explicit FTPS is the default. The provider reads the greeting, sends `AUTH TLS`, verifies the server certificate and hostname with rustls and the bundled WebPKI roots (or caller-supplied DER roots), performs the TLS handshake, and only then sends `PBSZ 0` and `PROT P`. It reads the account password and sends `USER`/`PASS` only after those protections succeed. A refused `AUTH`, a failed handshake, or a refused `PBSZ`/`PROT` returns an error and closes the connection; it never retries the same connection as clear-text FTP. `FtpOptions::plaintext()` selects clear-text FTP explicitly and is the only way to send credentials without TLS.

Passive transfers use `PASV` on IPv4 and `EPSV` on IPv6. The provider ignores the address advertised in the reply and connects the data socket to the control connection's peer address with the advertised port. It rejects port zero. An address supplied by the server cannot redirect the data connection to another host.

Remote paths are built from validated filename components and sent as raw bytes on Unix. The provider rejects carriage returns, line feeds, NUL, slash and backslash in a component, plus `.` and `..`, and limits the joined path to 4,096 bytes. This prevents command injection and path traversal before any network operation. A file reader requests binary mode, uses `SIZE` when the server supports it, and returns at most 64 KiB per call. Sequential ranges continue the same `RETR` stream; jumping to another offset closes that transfer and opens a fresh connection with `REST`. A server without `REST` reports non-zero offsets as unsupported. Each operation observes the caller's deadline and the provider's shutdown token. Connections have a ten-second connect limit, response and data reads have a five-second limit, and the provider admits eight concurrent operations or readers. A dropped or cancelled transfer releases its connection; a later read on the same file reconnects at the requested offset.

Directory enumeration uses `MLSD` only. The provider returns at most 128 entries per page and bounds each line to 8 KiB, each reader to 32 MiB, 262,144 entries and one million lines. It skips the `cdir`/`pdir` records and names that cannot be a single safe component. A malformed record or an exceeded bound makes the call report the error and releases the connection; later calls report the stored error. `LIST` and `NLST` output is not parsed because their format depends on server locale and options. Servers without `MLSD` report directory access as unsupported.

This first batch is read-only. FTP `STOR` overwrites an existing name and has no portable operation that both creates and refuses an existing destination, so the provider exposes no upload or save operation. Keep file-manager write actions disabled for FTP until a server-specific no-overwrite guarantee is selected.

The adapter uses bounded control replies and streams `MLSD` records a page at a time. The `suppaftp` 13.1.0 candidate collects the asynchronous `mlsd()` result in memory before returning it and traces control commands. [suppaftp source](https://docs.rs/crate/suppaftp/13.1.0/source/src/async_ftp/tokio_ftp.rs)

## Legacy SCP transfers

`termera_protocols::ssh::ScpFiles` transfers individual files with the protocol used by OpenSSH `scp -O`. It reuses the saved SSH profile, scoped credentials, pinned host keys and configured jump hosts. Paths start in the remote account's initial directory and follow its filesystem permissions. Filename components containing carriage returns or newlines are rejected because SCP encodes metadata on one line. [OpenSSH scp](https://man.openbsd.org/scp)

`open_read` validates the sender's filename and size and exposes a sequential `FileReader`. The last chunk is delivered after SCP acknowledges completion and the remote command exits successfully. Use `LocalFiles::receive_new_file` to publish a download at a vacant local name. Start a new read at byte zero to retry.

`upload_new_file` streams a size-known file into a remote private directory at mode `0600` and reports byte progress. The server needs a POSIX-compatible login shell, `sh`, OpenSSH `scp`, `mktemp` and `ln -T`. Termera explicitly requests publication after SCP acknowledges the complete file. The hard link safely rejects an existing destination. The shell removes its private staging directory on exit. If the SSH connection is lost during publication, check the destination before retrying.

## WebDAV browsing

`termera_protocols::webdav::WebDavFiles` lists and reads one collection for an owner. Use HTTPS and the bundled WebPKI trust roots when supplying Basic credentials. Plain HTTP is available for anonymous access. The client uses the configured origin directly and rejects redirects. The server enforces access to the collection and its backing filesystem. [WebDAV protocol](https://www.rfc-editor.org/rfc/rfc4918)

The adapter requests a depth-one `PROPFIND` and checks each returned URI against the collection. It caps the response at 2 MiB and delivers up to 128 entries per page. Range reads require HTTP `206` and a matching `Content-Range`. An HTTP `416` with the file length marks EOF when the offset is at or beyond that length. Each request has a ten-second limit and also observes the caller's deadline and provider shutdown. Native Files integration and mutations are pending.

## S3-compatible browsing

`termera_protocols::s3::S3Files` lists and reads one prefix in an S3-compatible bucket for an owner. Configure an HTTPS origin, a region, a bucket and explicit credentials. Requests use path-style bucket addressing and Signature Version 4. TLS uses the bundled WebPKI roots. [AWS Signature Version 4](https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-authenticating-requests.html)

Listing sends `ListObjectsV2` with `/` as the delimiter and follows the service's continuation token. The provider checks each key against the selected prefix, caps response bodies and returns up to 128 entries per page. Reads use object metadata to identify EOF and request up to 64 KiB with a validated range response. Calls observe a ten-second limit, the caller's deadline and provider shutdown. Native Files integration and object mutations are pending. [ListObjectsV2](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html)

The adapter pins `object_store` 0.14.2 with the AWS, reqwest and `ring` features needed for signed requests. The crate offers MIT or Apache-2.0 licensing. The OSV review identified a maintenance advisory for the transitive `humantime` 2.4.0 dependency. [object_store](https://crates.io/crates/object_store/0.14.2) · [RUSTSEC-2026-0542](https://rustsec.org/advisories/RUSTSEC-2026-0542.html)

## SMB browsing

`termera_protocols::smb::SmbFiles` lists directories and reads regular files from one disk share over direct TCP. It uses a named NTLM account with an owner-scoped `SecretStore` reference. The retrieved bytes and the SSPI password copy are zeroized on drop. Session setup verifies SMB signing, and the provider requires encryption for established sessions. SMB 3.0 is the minimum dialect because it introduced encryption. Guest and anonymous sessions are rejected. The provider connects directly to the configured share and disables DFS referral resolution. [SMB2/3 protocol](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-smb2/5606ad47-5ee0-437a-817e-70c366052962)

Paths are built from `FileName` components that have valid Unicode and SMB filename syntax. Joined paths are capped at 4,096 bytes. The provider omits invalid names from listings and rejects final-component reparse points on open. The server enforces access to the share and its backing filesystem. Authenticated servers can still resolve intermediate components according to their own link policy.

Directory queries request up to 8 KiB and return pages of up to 128 entries. Incoming TCP frames are capped before allocation. Range reads return up to 64 KiB. Open directory readers and active range calls share eight slots per provider. Each open, read or page call observes a ten-second limit, the caller's deadline and provider shutdown. Discarding a reader releases its SMB session. Native Files integration and mutations are pending.

`smb` 0.12.2 was published on 2026-12-02 and is MIT licensed. Termera enables its async, signing, and encryption features and uses SSPI for NTLM. SSPI is available under MIT or Apache-2.0. The OSV review on 2026-12-05 returned no matches for `smb` 0.12.2 or `sspi` 0.23.1. Upstream lists Linux, macOS, and Windows. The hosted Samba fixture exercises Linux interoperability. Desktop builds and Android cross-compilation are covered by the workspace workflow. Windows Server and Android SMB interoperability require separate tests. [smb release and features](https://docs.rs/crate/smb/0.12.2/features) · [SSPI release](https://docs.rs/crate/sspi/0.23.1) · [OSV](https://osv.dev/)

The Linux interoperability test uses a Samba share on loopback with SMB3, mandatory signing, and required encryption. It checks multipage and empty directories, offsets, EOF, a denied owner, a wrong password, and shutdown. `.github/workflows/smb.yml` creates the fixture and supplies `TERMERA_SMB_FIXTURE`, `TERMERA_SMB_SHARE`, `TERMERA_SMB_USER`, and `TERMERA_SMB_PASSWORD` to the ignored `interoperates_with_encrypted_samba` test. [Samba configuration](https://www.samba.org/samba/docs/4.19/man-html/smb.conf.5.html)

## Remote endpoints in native files

The desktop Files pane mounts one saved endpoint in its right pane. A saved endpoint stores only routing metadata: host, port, collection URL, bucket prefix and account name. Secret material is supplied when the endpoint opens and is released with the mount. FTP profiles select explicit TLS or clear-text FTP; WebDAV profiles accept credentials only for HTTPS and browse plain HTTP anonymously; S3 profiles keep the access key id, region, bucket and prefix and require the secret access key. A typed secret is held in memory for that mount and is never written to the profile.

Browsing, pagination, preview and download share the local queue, progress, cancellation and retry paths with SFTP. WebDAV and S3 read a bounded range by path, so a download passes the listing's byte length to the staged local transfer and fails with `Unsupported` when the protocol reports no length. The copy action into a remote pane, folder creation, rename and delete are offered only for SFTP: FTP `STOR`, WebDAV `PUT` and S3 `PutObject` all replace an existing name, so these providers stay read-only until a create-only publication path is verified for each of them. [WebDAV mutations](https://github.com/sagehou/termera/issues/13)

## Resuming an interrupted transfer

The desktop queue can keep the last interrupted transfer's confirmed bytes. On retry, local copies and SFTP downloads compare those bytes with the source through bounded reads and then append the suffix to the existing staging file. An SFTP download reads the prefix again over the connection to verify it. A different source length or prefix invalidates the checkpoint. The complete file is published at a vacant name by the same hard-link operation as a new transfer.

For uploads, OpenSSH `copy-data` version 1 lets a fresh SFTP session copy the acknowledged prefix into a new exclusive staging file. Termera compares that prefix with the source before sending new chunks. It keeps the old staging file until the copied prefix has been checked. Uploads still require `hardlink@openssh.com` for publication. Servers without `copy-data` can retry the upload from byte zero. [OpenSSH protocol](https://github.com/openssh/openssh-portable/blob/V_9_6_P1/PROTOCOL)

Checkpoints live with the running queue and its provider. **Discard partial** releases the retained file. A subsequent queue failure can replace the retained transfer, and disconnecting drops the checkpoint for that SFTP connection. A remote interruption can leave a private staging file if the server is unreachable during cleanup. [Native file workspace](NATIVE_SHELL.md#files)

## Text preview and copies

The desktop viewer opens one regular file and reads through its original handle with an operation deadline and a 64 KiB byte limit. It accepts UTF-8 text with tabs and line breaks. Drafts stay in memory. Local and SFTP saves reuse the staged publication paths and the server extension checks described above. [Native file workspace](NATIVE_SHELL.md#files)

On Linux and macOS, the local provider opens the original with `O_NOFOLLOW` and takes a nonblocking exclusive advisory lock. It stages and syncs the replacement in a private `0700` directory, checks the loaded bytes and the entry's identity and metadata, and publishes with a same-filesystem atomic rename. It retains the owner, group and permission bits on regular single-link files. Use **Save copy** for files with extended attributes, extended ACLs, special mode bits or macOS file flags. A writer outside the advisory lock can still act between the final check and rename.

On Windows, the provider opens the original without following reparse points and denies concurrent write access while checking its bytes, identity and metadata. It syncs a private staged file and verifies its owner, group, DACL and integrity label before publishing through the staged file handle within the opened directory. It retains the creation time and basic file attributes. This requires a local volume with handle-relative replacement support. Reparse points, multiple links, named streams and files with special attributes can use **Save copy**. Windows keeps the final directory-entry check and rename as separate operations.

SFTP original-file saves require the server's `posix-rename@openssh.com` version 1 extension. The adapter writes and checks the complete draft in a private sibling directory, verifies the original through SFTP file-handle and pathname checks, and then requests an atomic replacement. It verifies the new file's size, mode, UID and GID before publication. SFTP v3 checks the snapshot and renames the file in separate requests. Use **Save copy** for files that depend on inode identity, hard links, ACLs or extended attributes, which SFTP v3 cannot portably inspect. If the server's commit reply is lost, the editor keeps the draft available for saving a copy. Reopen the original to check its current content before trying to save over it again.

## Dependency and verification

The adapter uses `cap-std` and `cap-primitives` 4.0.3 for handle-relative filesystem access. The upstream release supports Linux, macOS and Windows and offers MIT or Apache-2.0 licensing. Version 4.0.3 contains the upstream confinement fix. The OSV query on 2026-12-03 reported no advisory affecting the pinned versions. The Unix file opener reuses the workspace's `rustix` dependency to bound the effect of a path changing to a FIFO during a read. [cap-std release](https://docs.rs/crate/cap-std/4.0.3) · [OSV](https://osv.dev/)

`russh-sftp` 4.0.0 is Apache-2.0 licensed and was released on 2026-11-21. It uses Tokio on Linux, macOS, Windows and Android. Termera uses its packet limits, binary names and offset operations with the existing SSH transport. The OSV query on 2026-12-03 returned no advisory affecting the locked SFTP dependency or its newly introduced dependencies. [SFTP crate release](https://crates.io/crates/russh-sftp/4.0.0) · [OSV](https://osv.dev/)

Windows original-file saves use the already locked `windows-sys` 0.61.2 bindings. Microsoft maintains the Windows-only bindings under MIT or Apache-2.0. The adapter enables the file and security APIs required for handle-relative publication and permission checks. The OSV query on 2026-12-04 returned no advisory for the pinned release. [windows-sys release](https://docs.rs/crate/windows-sys/0.61.2) · [Windows rename API](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information) · [OSV](https://osv.dev/)

The FTP provider uses `rustls` 0.23.48 with the existing `ring` backend, `tokio-rustls` 0.26.6 and `webpki-roots` 1.0.12. The root bundle supports certificate and hostname verification on desktop, Android and the server. `FtpTls::with_der_roots` accepts a private CA while retaining hostname checks. [Rustls](https://docs.rs/rustls/0.23.48/rustls/) · [Tokio Rustls](https://docs.rs/tokio-rustls/0.26.6/tokio_rustls/) · [WebPKI roots](https://docs.rs/webpki-roots/1.0.12/webpki_roots/)

```sh
cargo test --locked -p termera-domain -p termera-files
cargo test --locked -p termera-protocols ftp
cargo test --locked -p termera-test-fixtures --test ftp
cargo test --locked -p termera-test-fixtures --test ssh sftp_pages_and_ranges
cargo clippy --locked -p termera-files -p termera-protocols --all-targets -- -D warnings
```

The tests cover component validation, cancellation and retry, directory pagination, regular-file ranges, cross-owner denial, containment of symlinks, and complete publication, cancellation and overwrite conflicts during local copies. A loopback SSH peer exercises host trust, binary SFTP transfers and a 2 MiB download into a disposable local root. The local tests also check root-relative mutations, no-overwrite rename, and cleanup when a remote source stalls. Linux CI runs an independent OpenSSH SFTP server to verify raw filenames, uploads, cleanup after cancellation and short sources, creation modes, rename and deletion. Its original-save cases check replacement of a binary filename, metadata retention, snapshot conflicts, symlinks and staging cleanup. The server executable defaults to `/usr/lib/openssh/sftp-server`. Set `TERMERA_OPENSSH_SFTP_SERVER` to override that path when running `cargo test --locked -p termera-test-fixtures --test ssh interoperates_with_openssh_sftp_server -- --ignored`.

The FTP loopback tests exercise explicit TLS refusal and handshake failure before any credential, passive data pinned to the control peer despite a forged `PASV` address, bounded ranges with `REST`, bounded `MLSD` pages and oversized-line rejection, owner and shutdown denial, cancellation during a stalled read, and credential/remote-text log exclusion. The Linux-only ignored interoperability test uses a real FTPS server and a caller-supplied DER root:

```sh
TERMERA_FTP_FIXTURE=127.0.0.1:2121 \
TERMERA_FTP_USER=ftpfixture \
TERMERA_FTP_PASSWORD="$fixture_password" \
TERMERA_FTP_ROOT_CERT="$fixture_ca_der" \
cargo test --locked -p termera-test-fixtures --test ftp explicit_tls_interoperates_with_proftpd -- --ignored
```

GitHub Actions starts ProFTPD on loopback with TLS required on both channels. It creates a temporary CA, a server certificate for `127.0.0.1` and an isolated account. The test rejects the untrusted certificate before using the fixture CA to read `hello.txt` and list its parent with `MLSD`.
