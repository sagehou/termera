# Windows native workspace visual acceptance

Applies to the [approved workspace](https://github.com/sagehou/termera/blob/03bbdcf0354644a33c11836003efe73ea4d882df/docs/design/p24-approved/README.md) and gates [#94](https://github.com/sagehou/termera/issues/94). This is a native UI check, not a browser check. Run from a disposable Windows x64 test account and keep a separate clean profile. No actual hostnames, terminal output, keys or tokens in captured fixtures.

## Capture the same executable

Use the Windows x64 archive built from the candidate SHA. Keep the system titlebar and normal Windows accessibility controls intact. Capture native PNGs for English and Simplified Chinese at 100% and 150% display scaling. If hosted capture uses an app scale override instead of system settings, label it as such; it does not prove physical-device native DPI handling.

First, extract the ZIP into a clean directory and launch `termera.exe` with no flags or forced Slint renderer. The hosted startup check requires a visible Termera window, an on-disk profile, and a clean exit through the normal window-close event. The screenshot fixture remains a separate check and cannot substitute for ordinary startup.

1. **No saved hosts:** launch with an empty test profile. The default is graphite; an explicitly saved Light, System or High Contrast selection still wins. The left host panel and bottom settings entry are visible. There is one primary create action, no blank legacy white page, and no duplicate primary action at the top.
2. **Connected:** connect to one disposable SSH endpoint and open two distinct tabs. Confirm host search and tab controls are discoverable, both panels have full corner radii, and the terminal remains the largest working surface at normal desktop width. At narrow widths, inspect fallback instead of squeezing the terminal below usability.
3. **Files and Transfers:** open in the workspace beside the live terminal. Check browse, refresh, upload/download and cancellation using disposable files. Close and reopen the dock and confirm the terminal input and transfer state remain valid. Validate the separate full Files route if retained for narrow views. A disconnected or unsupported state must say so.
4. **AI:** do not pass native AI by showing an icon or a placeholder. A live model and per-SSH-instance binding require independent acceptance.
5. **Settings:** settings opens from the bottom-left, and returning preserves the workspace. Test keyboard navigation, contrast and DPI without exposing private data.

At the approved 1440 px reference, the host list is about 210 px, the terminal about 775 px, the open dock about 356 px and the persistent tool rail about 36 px, with roughly 8–10 px panel gaps. These figures guide the broad desktop layout, not forced physical pixels at other scales. Compare matching states side by side; do not compare a seeded connected screen to a blank first launch, or mark a real Windows screenshot as passed from Linux rendering, a browser image or a functional test.
