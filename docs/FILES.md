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

The Android workspace lists up to 128 documents per page, retains the latest 4,096 entries and previews plain UTF-8 text up to 64 KiB. Directory changes made by a provider between pages can affect the results. Termera runs content-provider calls off the UI thread, releases each cursor or input stream, and signals cancellation after a 15-second deadline or when the app closes. Providers can take longer to finish a blocked read. [Android Files](NATIVE_SHELL.md#files)

Open **Files** on a saved SSH profile or from the phone session menu. Verify the server and sign in separately. The mount uses a single authenticated SSH transport, with a new SFTP channel per operation. A disconnect requires a fresh login. The phone switches between the local tree and the SFTP directory. Both panes support paging, refresh, parent navigation and read-only text preview.

Select a regular file and choose **Upload** or **Download**. The Android client admits one file at a time and buffers up to 4 MiB of content, plus transient Java and JNI copies. The operation deadline is 45 seconds. Uploads use the existing exclusive staging and hard-link publication path. Downloads read the complete remote file before creating a new child under the selected system folder. The system provider may choose a different name on collision. Only providers granting write access can receive downloads. No persistent grant is requested. Stop and repeat the action to retry from the beginning. After a confirmed transfer the first destination page refreshes automatically. A failed refresh leaves a saved-copy notice. Losing access to the active system tree clears local selections without dropping SFTP. A remote denial leaves the local tree intact. Cancellation or an I/O error during a provider write triggers best-effort deletion of the new child. If permission is revoked or the process exits, a partial document may remain.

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

This provider is read-only. FTP `STOR` replaces an existing name (RFC 959), and neither RFC 959 nor RFC 3659 defines a conditional form of `STOR`. `APPE` appends to an existing file, and `STOU` lets the server choose a unique name, so neither can create a caller-selected name only when it is vacant. `REST`, `SIZE`, `MDTM` and `MLST` add resume and metadata support but no create-only store. A server-specific extension cannot be probed without sending a write. The provider therefore exposes no upload or save operation. Keep file-manager write actions disabled for FTP until a server-specific no-overwrite guarantee is selected and tested.

The adapter uses bounded control replies and streams `MLSD` records a page at a time. The `suppaftp` 13.1.0 candidate collects the asynchronous `mlsd()` result in memory before returning it and traces control commands. [suppaftp source](https://docs.rs/crate/suppaftp/13.1.0/source/src/async_ftp/tokio_ftp.rs)

## Legacy SCP transfers

`termera_protocols::ssh::ScpFiles` transfers individual files with the protocol used by OpenSSH `scp -O`. It reuses the saved SSH profile, scoped credentials, pinned host keys and configured jump hosts. Paths start in the remote account's initial directory and follow its filesystem permissions. Filename components containing carriage returns or newlines are rejected because SCP encodes metadata on one line. [OpenSSH scp](https://man.openbsd.org/scp)

`open_read` validates the sender's filename and size and exposes a sequential `FileReader`. The last chunk is delivered after SCP acknowledges completion and the remote command exits successfully. Use `LocalFiles::receive_new_file` to publish a download at a vacant local name. Start a new read at byte zero to retry.

`upload_new_file` streams a size-known file into a remote private directory at mode `0600` and reports byte progress. The server needs a POSIX-compatible login shell, `sh`, OpenSSH `scp`, `mktemp` and `ln -T`. Termera explicitly requests publication after SCP acknowledges the complete file. The hard link safely rejects an existing destination. The shell removes its private staging directory on exit. If the SSH connection is lost during publication, check the destination before retrying.

## WebDAV browsing and mutations

`termera_protocols::webdav::WebDavFiles` lists, reads and changes one collection for an owner. Use HTTPS and the bundled WebPKI trust roots when supplying Basic credentials. Plain HTTP is available for anonymous access only. The client uses the configured origin directly and rejects redirects. The server enforces access to the collection and its backing filesystem. [WebDAV protocol](https://www.rfc-editor.org/rfc/rfc4918)

The adapter requests a depth-one `PROPFIND` and checks each returned URI against the collection. It caps the response at 2 MiB and delivers up to 128 entries per page. Range reads require HTTP `206` and a matching `Content-Range`. An HTTP `416` with the file length marks EOF when the offset is at or beyond that length. Each request has a ten-second limit and also observes the caller's deadline and provider shutdown. The client admits eight concurrent operations.

### Create-only and conditional changes

`create_directory` sends `MKCOL` with `If-None-Match: *`. An existing mapping is a conflict: RFC 4918 requires `405 Method Not Allowed`, and the adapter also maps `409` and `412` to `Conflict`. A missing parent collection is usually reported as `409` and is therefore also a conflict.

`upload_new_file` caps the source at 64 MiB, reads the complete source into memory, writes it to a random `.termera-upload-*` sibling with `PUT` and `If-None-Match: *`, and publishes it with `MOVE` and `Overwrite: F` to an absolute `Destination` on the configured origin. The destination is never replaced: an existing entry makes the `MOVE` fail with `412`, and the staging entry is removed. `rename_new` uses the same `MOVE` request after a depth-zero metadata probe that supplies the collection-aware trailing slash. A `207 Multi-Status` answer becomes `OutcomeUnknown` because it can describe a partial move.

`remove_file` probes the entry first and refuses a collection, so a file action cannot trigger the recursive `DELETE` semantics of RFC 4918. It then sends `DELETE` with `If-Match` when the server reported a strong `ETag`; a weak or missing tag is omitted because `If-Match` never matches a weak tag. `remove_directory` requires a collection and an empty depth-one listing before the `DELETE`. The server performs the final deletion, so an entry created between the probe and the `DELETE` is removed with the collection.

`replace_small_file` accepts at most 64 KiB for the snapshot and the replacement. It reads the current metadata, requires a strong `ETag`, performs a `GET` with `If-Match` and compares the bounded body with the caller's snapshot, then sends one `PUT` with the same `If-Match` and the original media type. A concurrent change is a conflict. Unquoted `getetag` values reported by some servers (WsgiDAV, for example) are normalized to the quoted HTTP form. A server that reports only a weak tag, or none, is reported as unsupported rather than replaced unconditionally. A server that ignores `If-Match` on `PUT` cannot provide the lost-update guarantee; the adapter cannot detect that from the response.

Redirects are rejected, including redirects answered for a file. The only retry is the exact same-origin collection canonicalization that Apache-style servers return for a collection requested without its trailing slash: a `3xx` from a depth-zero `PROPFIND` is retried only when `Location` resolves to `url/` on the same origin with no user info, query, or fragment. A `MOVE` is never retried.

Status mapping for every mutation: `401` is `AuthenticationFailed`, `403` is `PermissionDenied`, `404` is `NotFound`, `405` is a conflict for `MKCOL` and unsupported for the other methods, `409`, `412` and `423` are `Conflict`, `413` and `507` are `ResourceExhausted`, and `501` is `Unsupported`. A `207` answer to `MOVE` is `OutcomeUnknown`; other unexpected statuses are `Unavailable`. A request timeout is `DeadlineExceeded` before a commit point and `OutcomeUnknown` after it.

Failure windows:

- `create_directory`: a timeout or cancellation after `MKCOL` is sent can still have created the collection. Before the request is sent nothing is created.
- `rename_new`: the `MOVE` may have been applied when its reply is lost; a retry then reports a conflict.
- `remove_file` and `remove_directory`: a lost reply can still have deleted the entry; a retry reports `NotFound`. For a collection, a child created after the depth-one probe is deleted by the server together with the collection.
- `upload_new_file`: if the staging `PUT` or the caller's source fails, the destination is never touched. The best-effort staging `DELETE` runs with a separate five-second limit; if the server cannot be reached, a hidden `.termera-upload-*` entry remains and the destination is still absent. Once the publish `MOVE` is in flight, a timeout or shutdown reports `OutcomeUnknown`, and the destination may exist. Progress counts source bytes; it can reach the total before the server acknowledges the publish.
- `replace_small_file`: the metadata `GET`, the snapshot comparison and the conditional `PUT` are separate requests. Before the `PUT` is sent, no replacement is made. Once it is in flight, a lost reply reports `OutcomeUnknown`; the server may have stored a partial body, so reopen and compare the content before retrying.

## S3-compatible browsing and mutations

`termera_protocols::s3::S3Files` lists, reads and changes one prefix in an S3-compatible bucket for an owner. Configure an HTTPS origin, a region, a bucket and explicit credentials. Requests use path-style bucket addressing and Signature Version 4. TLS uses the bundled WebPKI roots and can also trust a private CA supplied through `S3Config::with_root_certificate`. [AWS Signature Version 4](https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-authenticating-requests.html)

Listing sends `ListObjectsV2` with `/` as the delimiter and follows the service's continuation token. The provider checks each key against the selected prefix, caps response bodies and returns up to 128 entries per page. Reads use object metadata to identify EOF and request up to 64 KiB with a validated range response. The provider admits four concurrent operations and observes a ten-second budget per operation, the caller's deadline and provider shutdown. [ListObjectsV2](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html)

The adapter uses `object_store` 0.14.2, the current release, with the AWS, reqwest and `ring` features needed for signed requests. The crate offers MIT or Apache-2.0 licensing. Its transitive `humantime` 2.4.0 dependency is unmaintained because upstream `chrono` is: `RUSTSEC-2026-0542` affects every published version and has no fixed release, so there is nothing to upgrade to. The advisory is tracked under ADR-014 and is revisited when `object_store` drops or replaces the dependency. [object_store](https://crates.io/crates/object_store/0.14.2) · [RUSTSEC-2026-0542](https://rustsec.org/advisories/RUSTSEC-2026-0542.html)

### Create-only and conditional changes

`S3Config::with_verified_conditional_put` enables PUT mutations for deployments where `PutObject` honors both `If-None-Match: *` and `If-Match`. An S3-compatible server can ignore these headers and return success, so the caller supplies the verified capability. PUT mutations return `Unsupported` by default. Each request signs the exact key and its precondition and stays on the configured origin, bucket and prefix. [S3 conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html)

`create_directory` sends one zero-byte `PutObject` with `If-None-Match: *` to a key ending in `/`. An existing marker is a conflict. The unsuffixed object and any children are independent keys.

`upload_new_file` buffers a size-known source of at most 64 MiB in reads of at most 64 KiB and sends one `PutObject` with `If-None-Match: *`. An occupied key is a conflict. Progress counts source bytes and can reach the total before the server acknowledges the upload.

`remove_file` sends `HeadObject` so an absent key returns `NotFound`, then sends `DeleteObject` for that exact key. This operation only addresses unsuffixed keys. S3's path-style, general-purpose bucket API has no atomic rename, so `rename_new` returns `Unsupported`. Copying and deleting would use two separate commits even if the server guarded the destination copy. S3 Express `RenameObject` requires a directory bucket and a different endpoint and authentication model. [RenameObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_RenameObject.html)

`replace_small_file` accepts up to 64 KiB each for the snapshot and the replacement. It performs a bounded `GetObject`, compares the body with the caller's snapshot and sends one `PutObject` with `If-Match` using the strong, quoted `ETag` from the same GET. It reuses the response media type, defaulting to `application/octet-stream` if absent. An absent or weak tag is unsupported. The precondition compares ETags and cannot detect a metadata-only change that preserves the tag.

A `401` maps to `AuthenticationFailed`, `403` to `PermissionDenied` and `404` to `NotFound`. Codes `304`, `409`, `412` and `423` map to `Conflict`, `405` and `501` to `Unsupported`, and `413` and `507` to `ResourceExhausted`. Unexpected statuses map to `Unavailable` during probes and `OutcomeUnknown` after dispatching a mutation. A lost reply or provider shutdown at that point also maps to `OutcomeUnknown`. A timeout before dispatch is `DeadlineExceeded`. A timeout after dispatch is `OutcomeUnknown`.

Failure windows

- `create_directory` and `upload_new_file` send nothing until the source is ready and the request is signed. After dispatch, a lost reply can leave the complete marker or object at the target. The provider waits for the reply within the remaining budget even if the caller cancels. It never retries a mutation.
- `remove_file` probes and deletes in separate requests. A writer can replace the object between them, and the deletion then applies to the key's current object. A lost reply can leave the object deleted.
- `replace_small_file` sends the conditional PUT only after the snapshot comparison. A competing write that changes the ETag is a conflict. If the PUT reply is lost, reopen the object and compare the bytes before retrying.

## Remote endpoints in native files

The desktop Files pane mounts one saved endpoint in its right pane. A saved endpoint stores only routing metadata: host, port, collection URL, bucket prefix and account name. Secret material is supplied when the endpoint opens and is released with the mount. FTP profiles select explicit TLS or clear-text FTP; WebDAV profiles accept credentials only for HTTPS and browse plain HTTP anonymously; S3 profiles keep the access key id, region, bucket and prefix and require the secret access key. A typed secret is held in memory for that mount and is never written to the profile.

Browsing, pagination, preview and download share the local queue, progress, cancellation and retry paths with SFTP. WebDAV and S3 read a bounded range by path, so a download passes the listing's byte length to the staged local transfer and fails with `Unsupported` when the protocol reports no length.

Folder creation, single-entry rename, confirmed delete, copy into the remote pane and **Save copy** are offered for SFTP and WebDAV. A WebDAV upload is one staged `PUT` followed by the publishing `MOVE`, capped at 64 MiB, so it has no resumable checkpoint: a failed or cancelled upload restarts from byte zero and the destination stays absent. **Save original** is offered when the server reports a strong `ETag`; a weak or missing tag makes the provider report `Unsupported` instead of replacing the file. FTP stays read-only in the pane because `STOR` has no portable conditional form. An S3 mount also offers **New folder**, **Upload**, **Delete** and **Save copy**, but not rename or empty-directory deletion: a bucket prefix has no atomic no-overwrite move, and a prefix has no empty-collection delete. An S3 upload is one create-only `PutObject` capped at 64 MiB, so it has no checkpoint either. The pane reports a deployment that cannot answer a conditional `PUT` as unsupported on the first write. [WebDAV browsing and mutations](#webdav-browsing-and-mutations) · [S3-compatible browsing and mutations](#s3-compatible-browsing-and-mutations)

## Resuming an interrupted transfer

In **Settings → Files and transfers**, automatic numbering can choose a vacant sibling from up to 128 alternatives using the loaded destination names, including rows hidden by filters. The planner also reserves the other names in the same batch. It does not issue remote probes. The provider still performs create-only publication. A race, unknown name or exhausted search falls back to the normal conflict action. This setting excludes SCP and editor saves. Retry defaults to verification and resume. Selecting restart instead drops the partial on explicit retry and starts at offset zero.

The desktop queue retains confirmed bytes for each resumable interruption. Active, waiting and interrupted transfers share a limit of 17 jobs. The Transfers dock uses job identifiers so a late removal cannot affect a different job that has taken the same row. On retry, local copies and SFTP downloads compare those bytes with the source through bounded reads and then append the suffix to the existing staging file. An SFTP download reads the prefix again over the connection to verify it. A different source length or prefix invalidates the checkpoint. The complete file is published at a vacant name by the same hard-link operation as a new transfer.

For uploads, OpenSSH `copy-data` version 1 lets a fresh SFTP session copy the acknowledged prefix into a new exclusive staging file. Termera compares that prefix with the source before sending new chunks. It keeps the old staging file until the copied prefix has been checked. Uploads still require `hardlink@openssh.com` for publication. Servers without `copy-data` can retry the upload from byte zero. [OpenSSH protocol](https://github.com/openssh/openssh-portable/blob/V_9_6_P1/PROTOCOL)

Checkpoints live with the running queue and its provider. **Discard partial** releases the retained file. Later failures have their own entries. Disconnecting removes the checkpoints for that SFTP connection, and mounting a different local root releases prior checkpoints. A remote interruption can leave a private staging file if the server is unreachable during cleanup. [Native file workspace](NATIVE_SHELL.md#files)

## Text preview and copies

The desktop viewer opens one regular file and reads through its original handle with an operation deadline and a 64 KiB byte limit. It accepts UTF-8 text with tabs and line breaks. Drafts stay in memory. Local and SFTP saves reuse the staged publication paths and the server extension checks described above. [Native file workspace](NATIVE_SHELL.md#files)

On Linux and macOS, the local provider opens the original with `O_NOFOLLOW` and takes a nonblocking exclusive advisory lock. It stages and syncs the replacement in a private `0700` directory, checks the loaded bytes and the entry's identity and metadata, and publishes with a same-filesystem atomic rename. It retains the owner, group and permission bits on regular single-link files. Use **Save copy** for files with extended attributes, extended ACLs, special mode bits or macOS file flags. A writer outside the advisory lock can still act between the final check and rename.

On Windows, the provider opens the original without following reparse points and denies concurrent write access while checking its bytes, identity and metadata. It syncs a private staged file and verifies its owner, group, DACL and integrity label before publishing through the staged file handle within the opened directory. It retains the creation time and basic file attributes. This requires a local volume with handle-relative replacement support. Reparse points, multiple links, named streams and files with special attributes can use **Save copy**. Windows keeps the final directory-entry check and rename as separate operations.

SFTP original-file saves require the server's `posix-rename@openssh.com` version 1 extension. The adapter writes and checks the complete draft in a private sibling directory, verifies the original through SFTP file-handle and pathname checks, and then requests an atomic replacement. It verifies the new file's size, mode, UID and GID before publication. SFTP v3 checks the snapshot and renames the file in separate requests. Use **Save copy** for files that depend on inode identity, hard links, ACLs or extended attributes, which SFTP v3 cannot portably inspect. If the server's commit reply is lost, the editor keeps the draft available for saving a copy. Reopen the original to check its current content before trying to save over it again.

## Dependency and verification

The adapter uses `cap-std` and `cap-primitives` 4.0.3 for handle-relative filesystem access. The upstream release supports Linux, macOS and Windows and offers MIT or Apache-2.0 licensing. Version 4.0.3 contains the upstream confinement fix. The OSV query on 2026-12-03 reported no advisory affecting the pinned versions. The Unix file opener reuses the workspace's `rustix` dependency to bound the effect of a path changing to a FIFO during a read. [cap-std release](https://docs.rs/crate/cap-std/4.0.3) · [OSV](https://osv.dev/)

A read-only SMB provider needs the `smb` crate, and no published `smb` release resolves through released cryptography only. `smb` 0.13.0 is the current release (2026-12-06). It pins `sspi =0.23.1`, which requires `rsa =0.10.0-rc.18`, `pkcs1 =0.8.0-rc.4` and `picky =7.0.0-rc.27`. The released `rsa` 0.10.0 and `pkcs1` 0.8.0 now exist, but `sspi` has not adopted them; the SSH transport locks both through `russh` 0.65.4, whose requirements are `rsa ^0.10` and `pkcs1 ^0.8`. A caret requirement cannot be unified with an exact pre-release pin in the same semver-compatible range, so `cargo` cannot resolve the workspace with `smb` added.

A second, independent pin survives that one. `smb` 0.13.0 requires the non-optional `kbkdf ^0.1.0-rc.1`, and `kbkdf` has no stable release in that range: `0.0.1` is the only stable version and the newer `0.1.0-pre.0`, `0.1.0-rc.0` and `0.1.0-rc.1` are pre-releases. `smb` 0.10.3 and later carry this requirement. Older releases fail for other reasons: 0.10.3 through 0.11.1 pin `sspi` 0.18 on exact `crypto-bigint =0.7.0-rc.8`, 0.11.2 and 0.12.1 pin exact `ed25519-dalek` pre-releases through `sspi` 0.18.7 and 0.21.3, and `smb` 0.1.0 through 0.10.2 resolve only with pre-release `picky` 7.0.0-rc builds, which `sspi` 0.15 and 0.16 require. No published `smb` release resolves through released cryptography only.

Re-checked on 2026-12-09 with `cargo 1.100.1` in a scratch project outside the workspace. Adding `smb = "0.13"` beside `russh = "0.65.4"` fails in `cargo generate-lockfile`: "failed to select a version for `pkcs1`: `=0.8.0-rc.4` from `sspi` 0.23.1 against the `^0.8` selection `pkcs1` 0.8.0". Every non-yanked `smb` release was tried in turn beside `russh` 0.65.4. The 0.12 releases and 0.13.0 fail on `pkcs1`, 0.11.2 and 0.12.1 on `ed25519-dalek`, and 0.10.3 through 0.11.1 on `crypto-bigint`. `smb` 0.1.0 through 0.10.2 do resolve, but only with pre-release `picky` 7.0.0-rc builds, so none of them meets ADR-014 either. Resolving `smb = "0.13.0"` alone succeeds but locks `kbkdf 0.1.0-rc.1`, `picky 7.0.0-rc.27`, `pkcs1 0.8.0-rc.4` and `rsa 0.10.0-rc.18`. Upstream `sspi-rs` tracks the first pin as an open draft, "build(deps): move to picky 7.0.0-rc.31, rsa 0.10.0 and pkcs1 0.8.0" ([sspi-rs#819](https://github.com/devolutions/sspi-rs/pull/819), opened 2026-12-06); it stays blocked until `picky` 7.0.0-rc.31 and `picky-asn1-x509` 0.16.0 are published and `smb` picks up a release using them. `kbkdf` has no corresponding upstream change.

Moving the whole graph onto pre-release cryptography, dropping RSA from the SSH transport, or vendoring `sspi` are all unacceptable here, and ADR-014 rules out adopting a candidate that only resolves through pre-release builds. SMB therefore stays planned, with [#63](https://github.com/sagehou/termera/issues/63) open. The provider may start once a published `smb` and `sspi` depend only on released `rsa`, `pkcs1`, `picky` and `kbkdf`, verified with a resolver run before any provider code is added. [smb 0.13.0](https://crates.io/crates/smb/0.13.0) · [sspi releases](https://crates.io/crates/sspi) · [kbkdf releases](https://crates.io/crates/kbkdf) · [russh 0.65.4](https://crates.io/crates/russh/0.65.4)

`russh-sftp` 4.0.0 is Apache-2.0 licensed and was released on 2026-11-21. It uses Tokio on Linux, macOS, Windows and Android. Termera uses its packet limits, binary names and offset operations with the existing SSH transport. The OSV query on 2026-12-03 returned no advisory affecting the locked SFTP dependency or its newly introduced dependencies. [SFTP crate release](https://crates.io/crates/russh-sftp/4.0.0) · [OSV](https://osv.dev/)

Windows original-file saves use the `windows-sys` 0.101.0 bindings, the current release. Microsoft maintains the Windows-only bindings under MIT or Apache-2.0. The adapter enables the file and security APIs required for handle-relative publication and permission checks; `rustix` keeps its own 0.61.x build of the same crate for the non-Windows path, which is why both versions appear in `Cargo.lock`. The OSV query on 2026-12-05 returned no advisory for the pinned release. [windows-sys release](https://docs.rs/crate/windows-sys/0.101.0) · [Windows rename API](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information) · [OSV](https://osv.dev/)

The FTP provider uses `rustls` 0.23.48 with the existing `ring` backend, `tokio-rustls` 0.26.6 and `webpki-roots` 1.0.12. The root bundle supports certificate and hostname verification on desktop, Android and the server. `FtpTls::with_der_roots` accepts a private CA while retaining hostname checks. [Rustls](https://docs.rs/rustls/0.23.48/rustls/) · [Tokio Rustls](https://docs.rs/tokio-rustls/0.26.6/tokio_rustls/) · [WebPKI roots](https://docs.rs/webpki-roots/1.0.12/webpki_roots/)

```sh
cargo test --locked -p termera-domain -p termera-files
cargo test --locked -p termera-protocols ftp
cargo test --locked -p termera-protocols webdav
cargo test --locked -p termera-protocols s3
cargo test --locked -p termera-test-fixtures --test ftp
cargo test --locked -p termera-test-fixtures --test webdav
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

The WebDAV loopback tests exercise header construction for `MKCOL`, the staged `PUT` plus `MOVE` publication, `If-Match` replacement and deletion, unquoted server ETags, conflict mapping, redirect rejection, response bounds, cancellation and shutdown. The Linux-only ignored interoperability test uses a real WebDAV server:

```sh
TERMERA_WEBDAV_URL=http://127.0.0.1:8080/ \
cargo test --locked -p termera-test-fixtures --test webdav -- --ignored
```

GitHub Actions starts WsgiDAV 4.4.1 on a loopback port with an anonymous write-enabled root. The test creates a collection, publishes a 2 MiB file, refuses a duplicate upload and rename, conditionally replaces a small file, removes entries, verifies that no `.termera-upload-*` staging entry survives, and checks cancellation.

The S3 loopback tests cover signed conditional headers, confined keys, precondition conflicts, upload and snapshot limits, cancellation before dispatch and unknown outcomes after dispatch. The Linux-only ignored test uses an HTTPS loopback server with a disposable bucket. Supply its CA in PEM format and temporary alphanumeric credentials. It uses `curl` with SigV4 support to send independent requests to the same bucket.

```sh
TERMERA_S3_URL=https://127.0.0.1:9000 \
TERMERA_S3_BUCKET=termera-fixture \
TERMERA_S3_CA_CERT="$fixture_ca_pem" \
TERMERA_S3_ACCESS_KEY_ID="$fixture_access_key" \
TERMERA_S3_SECRET_ACCESS_KEY="$fixture_secret_key" \
cargo test --locked -p termera-test-fixtures --test s3 mutates_a_real_s3_prefix -- --ignored
```

The hosted job runs MinIO `RELEASE.2025-09-07T16-13-09Z`. It checks that `If-None-Match: *` rejects duplicate directory markers and duplicate uploads and that the uploaded bytes stay intact. It checks that a current `If-Match` permits a small replacement with its media type preserved, then sends a PUT with the prior ETag directly to MinIO and requires `412 Precondition Failed` with the new object intact. The job also checks cancellation before PUT and `NotFound` after deletion. [MinIO workflow](../.github/workflows/s3-mutations.yml)

## Acceptance coverage for #13

P24B–D require SFTP journeys on each target, including browser delivery and Android document grants. Preserve the desktop adapters and the unresolved [SMB investigation](https://github.com/sagehou/termera/issues/63) outside P0. [P24 delivery order](EXECUTION_ORDER.md#p24-delivery-order)

Each acceptance criterion in the P15 issue maps to a hosted check, so a claim of support can be traced to an automation run.

| Criterion | Evidence | State |
|---|---|---|
| Listing, read, write, rename, delete per provider | `termera-test-fixtures`: `ssh::interoperates_with_openssh_sftp_server`, `scp::transfers_through_openssh_and_the_local_file_provider`, `ftp::explicit_tls_interoperates_with_proftpd`, `webdav::mutates_a_real_webdav_collection`, `s3::mutates_a_real_s3_prefix`; in-crate tests cover request construction, bounds and conflict mapping | Covered for local, SFTP, SCP, WebDAV and S3. FTP is read-only by design. SMB is blocked |
| Permissions where supported | Cross-owner requests return `NotFound`; server-side denial maps to `PermissionDenied`; FTP and the remote adapters reject root escape, `.`, `..` and control characters | Covered at each provider boundary; the server remains authoritative |
| Large transfer | The WebDAV fixture uploads just over 2 MiB and the S3 fixture just over 128 KiB; the SSH loopback reads a 2 MiB tree; local copies stream 64 KiB chunks | Covered within the documented limits (64 MiB uploads, 1 GiB ZMODEM) |
| Interrupted transfer | SFTP resume through `copy-data`, local and SFTP partial checkpoints, staging cleanup on cancellation | Covered for local and SFTP. WebDAV and S3 uploads restart from zero by design |
| Cancellation | Every provider has a cancellation test; the desktop queue's stop path has shell smoke coverage | Covered |
| Partial failure | The batch-delete smoke reports deleted and total counts and keeps non-empty folders; the queue continues after a failed file | Covered |
| Large directory responsiveness | `Files large directory` builds 100,000 entries, pages 128 at a time, scripts ten scroll pages over three trials and bounds both the browse deadline and the event-loop gap | Covered for the local provider; remote panes share the same page and retained-row limits |
| Symlink and path traversal | The local provider denies symlink escape; every adapter rejects `.`, `..`, separators and control characters before a request | Covered |
| Overwrite safety | Local, SFTP, SCP, WebDAV and S3 each have a no-overwrite publication path with a conflict test | Covered |
| ZMODEM against rz/sz | [ZMODEM workflow](../.github/workflows/zmodem.yml) exercises both `sz` receive and `rz` send with real peers | Runtime interoperability tests in both directions. Live client acceptance pending |

## Windows transfer acceptance

Open the saved SSH profile in Files, check the host key and mount SFTP. Queue a copy in each direction. Cancel during progress, confirm no final destination was published, then retry to a free name. Keep an existing destination intact on conflict. Compare the complete downloaded and uploaded bytes with the source. The [P24B fixture](evidence/p24/README.md#p24b-windows-workstation) exercises providers and transfer cancellation separately from Slint window tests.

## Docker Web SFTP

[Browser API](CORE_API.md#docker-web-workstation-routes) · [Service](WEB_SERVICE.md)

Select an approved SSH profile. The server uses the same owner-scoped provider, pin and encrypted credential as the shell. Paths are arrays relative to the remote working directory. Reject empty names, dot segments, separators, colons, control characters, depth above 64 or components over 255 bytes. Enforce filesystem isolation on the SSH host, including symlinks and shell access.

List reads at most 16 provider pages and displays UTF-8 entries. Use mkdir, rename with a destination array, remove or rmdir for individual changes. Upload includes a lowercase SHA-256 digest checked before create-only publication. Download returns x-content-sha256, checked in the browser before saving. Digests cover the browser-to-service payload. The deployment test also compares uploaded and downloaded bytes. Files can preview plain UTF-8 files up to 64 KiB in the right dock, without navigating away or downloading. The server enforces that separate preview limit, and the browser verifies the digest and rejects malformed or binary text.

The Web editor keeps an unsaved draft in authenticated profile memory while switching tools. Sign-out, reload, account change, or a detected change of SSH destination clears it. The browser preserves a UTF-8 BOM and uniform LF, CR or CRLF endings. Mixed line endings restrict editing to a new LF copy. Both originals and drafts are limited to 64 KiB each. The client sends the selected SSH host, port and username as a precondition. The service connects only through the stored profile.

Save copy uses create-only publication. Save original requires confirmation and reuses the SFTP provider's byte, mode and ownership checks before POSIX rename. A conflicting change, missing server support or an uncertain reply leaves the draft available as a copy. The client never replays a replacement. The final check and rename are separate operations, so an external writer can still race that short interval. Avoid concurrent writers. Replacement creates a new inode and does not guarantee hard-link, ACL or extended attribute preservation.

One operation per owner and eight per service can run concurrently. Each has a 60-second budget. Transfers buffer up to 4 MiB per file. Stop cancels the request and signals its ticket. Retry restarts the transfer from zero. Refresh after uncertain publication and inspect the destination before retrying. Existing files are never silently replaced.

## Desktop directory filter

The desktop Files dock and expanded desktop panes filter up to 4,096 loaded names per pane. A query uses at most 255 characters. The comparison lowercases the displayed names and query, including non-ASCII characters. The sort uses the same keys and preserves provider order for ties. Loading another page remaps selected rows, keyboard focus and the range anchor by provider index. Eviction drops only selections that leave the retained window. Reloading the directory or navigating away resets the filter and sort.

The view stores indices into the original directory page. Preview, navigation, transfers, rename and deletion resolve the provider's original file name from those indices. A zero-result filter offers Clear search. Filtering performs no network request and does not scan unloaded pages.
