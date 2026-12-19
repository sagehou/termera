# Settings, themes and import/export

P21 implements a UI-independent settings document for appearance, terminal palettes, backgrounds and keyboard shortcuts, together with schema migration and the version 2 configuration archive. [P21 / #18](https://github.com/sagehou/termera/issues/18)

## Document

`termera-settings` owns `SettingsDocument`, a bounded JSON document with `version: 2`:

```json
{
  "version": 2,
  "appearance": {
    "theme": "system",
    "terminal_theme": { "kind": "builtin", "id": "termera-dark" },
    "background": { "kind": "default" }
  },
  "keybindings": {},
  "locale_fallback": "en"
}
```

- **Interface theme** is `system`, `light`, `dark` or `high-contrast`. `system` follows the host or browser preference; the native and Web shells resolve it.
- **Terminal theme** is one of the built-in `termera-dark`, `termera-light` and `termera-high-contrast` palettes, or a custom palette with foreground, background, cursor and sixteen ANSI colours. A custom palette is rejected when its foreground-to-background contrast is below 3:1. Colours use `#RRGGBB`.
- **Background** is the default, a solid colour, or a locally managed image asset with a 0–100 dimming value. The document carries only the opaque asset identifier; image bytes and filesystem paths stay on the device and never enter an export or a sync revision.
- **Keybindings** map stable command identifiers to validated platform-independent chords. Commands are a fixed allowlist in `termera-settings`; unknown ids are rejected in the current version and dropped with a warning during migration. A chord requires a modifier for character keys, and function keys may stand alone. Duplicate effective chords are rejected as a conflict. Platform defaults cover the command palette, terminal capture and release, file operations, pane switching, and workspace split/close actions.
- **Fallback locale** is a BCP 47 tag used for incomplete translation catalogs. The locale override used at startup remains in the existing owner-scoped preference record.

All values are validated on construction, decoding and encoding. An encoded document is limited to 64 KiB.

## Migration

- A missing document uses safe defaults.
- Version 1 is the flat legacy shape (`theme`, `terminal_theme` and `keybindings`). Migration preserves valid values, drops unknown commands and duplicate or invalid chords with `SettingsWarning` entries, and replaces an unknown theme or terminal-theme name with the built-in default. The locale fallback defaults to English.
- Version 2 is strict: an unknown command, invalid chord, unsupported theme id, malformed background or future version is rejected instead of partially applied.
- Documents are re-encoded at the current version on the next save. Existing locale preferences are preserved by the storage migration and the archive importer.

## Storage and archives

Schema 3 adds an owner-scoped `settings` table. `SqliteStore::settings` returns the stored document or defaults; `save_settings` validates and replaces it in one transaction. The table rejects values above 64 KiB.

Configuration archive version 2 adds an optional `settings` object to the profile, workspace and locale archive. Version 1 archives remain readable and leave the destination settings unchanged when the field is absent. Import continues to abort atomically on a profile ID, workspace name or locale conflict; it also aborts when the destination has different settings, and writes the imported document when the destination has none. Credential references are never exported.

`merge_configuration` performs the three-way merge used by sync. Connection records merge by profile ID, workspaces by name, locale as one value, and settings recursively by object key. The `keybindings` map therefore merges per command, while an ANSI palette array is atomic. `replace_configuration` applies an already merged archive atomically: it deletes absent workspaces and stale profiles, upserts the archive, preserves existing credential references for retained profile IDs, and sets or clears locale, settings and workspaces. Destructive replacement is only reachable through an explicit merged archive.

## Clients

Native **Diagnostics** shows the application version, OS and architecture, UI scale, terminal engine version and the active supported language. Copy diagnostics sends exactly that preview to the clipboard. It excludes paths, hostnames, account names, transcripts, credentials and identifiers.

Desktop **Files and transfers** stores name conflict and retry preferences per local owner outside portable archives. The default is to ask and verify resumable partials. Automatic numbering applies to names already loaded in the target pane at admission. An unforeseen collision still asks. Restart from zero discards a checkpoint only when the user explicitly retries. Changing the setting alone never starts a transfer or discards bytes. Neither option grants access to any directory.

In native terminal builds open **Settings → SSH host keys**. Select an endpoint to review its full SHA256 fingerprint. Cancel keeps the key. Forget key removes only that owner’s reviewed host and port if the saved fingerprint still matches. Refresh reads the current list from local storage, including keys for deleted profiles. Removing a pin leaves live sessions and open SFTP mounts alone. Verify any new key independently before reconnecting.

In desktop and Android builds, Terminal palette changes the preview and running terminal sessions independently of the interface theme. The default dark preset uses the approved graphite background and sand cursor. Light and high contrast use the existing built-in palettes. Defaults for text, background, cursor and the first sixteen ANSI entries are sent to Ghostty through a per-connector watch. An idle screen repaints without resending terminal output or sending input to the PTY. The selection uses the portable settings document, including any imported custom palette. Selecting a preset replaces the current palette in that document.

Desktop and Android builds with a terminal provide a Terminal section with a live preview, cursor shape (underline, bar or block), optional blink, font size (11–22 px, default 14) and history for new transports (300, 500, 1500 or 5000 lines, default 500). The byte cap of 1 MiB still applies. Font changes reflow visible panes on return to the workspace. A steady underline is the default. Blinking runs only in the preview or while an active pane captures input with a visible cursor. Reset restores all four defaults. These preferences are stored separately per local owner, excluded from portable archives and sync, and independent of the browser preferences.

[Gateway and models](NATIVE_SHELL.md#desktop-ai-chat) supports local OpenAI-compatible HTTP on 127.0.0.1 or authenticated HTTPS for OpenAI and Anthropic on desktop. Both startup environment values and manual edits require the whole model list to validate. Duplicate IDs, invalid entries and lists over 16 are rejected. The optional OS credential store holds one HTTPS gateway per owner. Settings sync and SQLite exclude this entry. A fresh start uses the local environment until the user explicitly loads or applies a gateway.

The native Settings surface lists the manifest's languages instead of a hardcoded English and Simplified Chinese pair. The Web proof generates the same list from `locales/catalog.json`. The Web terminal previews three presets and three cursor shapes. A custom theme editor, background image picker and shortcut recorder remain presentation work; the model, validation, persistence, migration and synchronization are complete and tested.

## Update channel requirements

Automatic updates remain outside the [P24 release gate](RELEASE.md#p23-disposition-for-p24). P21 records the requirements that the settings and sync model impose:

- An update payload is authenticated with a platform release signature and a manifest signature before installation.
- The manifest names the exact version, channel, platform, architecture and artifact digest. A downgrade without an explicit operator decision is refused.
- Downloads are staged outside the installed application, verified after transfer, and installed only on explicit confirmation or an approved automatic policy.
- Rollback keeps the previous verified artifact available until the new version starts successfully.
- Update and channel state is owner- or administrator-scoped, never synchronized as a user preference, and never includes credentials.
- Failures report a stable code and leave the installed version runnable.

## Verification

```sh
cargo test --locked -p termera-settings
cargo test --locked -p termera-storage
cargo test --locked -p termera-storage --test configuration
cargo test --locked -p termera-sync
```

The tests cover colour parsing and contrast, palette and background validation, chord parsing and duplicate detection, document round trips, version 1 salvage, future-version rejection, SQLite schema 3 migration, settings persistence, archive version 1 and 2 imports, encrypted archives, deterministic merge conflicts and credential-preserving replacement. [Sync contract](SYNC.md) · [Interface language](I18N.md)
