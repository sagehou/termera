# License strategy

## Approved decision

**Termera source code: GNU General Public License v3.0 only (SPDX: `GPL-3.0-only`).**

**Slint framework: GNU GPLv3 option.**

The repository owner selected GPL-3.0-only for Termera. The root `LICENSE` file contains the unmodified GNU GPL version 3 text. This project does not grant "or later" rights.

Slint's official licensing documentation states that the Slint framework can be used under GPLv3 at no cost for open-source applications on desktop, mobile, Web, and embedded platforms. Slint also explains that an application's own files may use GPLv3-compatible licenses. Termera chooses GPL-3.0-only consistently for its own source.

## Why GPL-3.0-only

- It is an established open-source license supported by Slint.
- It avoids the Royalty-free route's attribution and developer-seat ambiguity.
- It provides strong copyleft: distributed modified versions and combined derivative applications remain under GPLv3-compatible terms.
- It permits commercial activity, including selling copies, support, or services, while preserving recipients' GPL rights.
- It is compatible with common permissive dependencies such as MIT and Apache-2.0, subject to the exact dependency terms and preservation of notices.

## Consequences and obligations

1. **Source distribution:** when conveying object-code builds, provide the Corresponding Source or a GPLv3-compliant equivalent source access/offer.
2. **Notices:** preserve copyright, license, warranty-disclaimer, and third-party notices.
3. **Interactive UI:** provide the appropriate legal notices required by GPLv3 section 5(d), including a visible way to view the license.
4. **Dependencies:** audit direct/transitive Rust crates, native libraries, fonts, icons, generated assets, and bundled tools. Do not include dependencies whose terms are incompatible with GPL-3.0-only.
5. **Contributions:** contributions to Termera are submitted under GPL-3.0-only unless a separate contributor agreement or explicit exception is adopted. Contributors retain copyright in their contributions.
6. **No proprietary relicensing by default:** the project does not grant downstream users permission to distribute a combined Termera derivative under a proprietary license.
7. **Web deployment:** GPL-3.0-only is not AGPL. Running a modified server for users over a network, without conveying a copy, does not by itself trigger GPLv3 source-conveyance obligations. If network-use source disclosure is desired later, consider AGPL-3.0 as a separate project decision.

## Slint

Use the Slint framework under the GPLv3 option documented by the upstream project. Slint's public licensing documentation describes this option as free for open-source applications across desktop, mobile, Web, and embedded platforms.

Slint's repository contains multiple license categories. The framework, documentation, examples, and third-party assets may not all share the same license. Review the actual license metadata for every Slint component or asset that is copied or redistributed. Preserve its required notices.

## Repository requirements

- `LICENSE`: full GNU GPL version 3 text (present).
- Source files: use SPDX identifier `GPL-3.0-only`.
- `THIRD_PARTY_NOTICES.md`: present and generated from `Cargo.lock` by `tools/check_notices.py`, which CI runs. Regenerate with `--write` after a dependency change. It lists every crate reachable on a release target, the reviewed terms and the review note.
- Application About / Legal screen: display copyright, warranty disclaimer, GPL rights notice, and a direct way to view the full license, satisfying GPLv3 section 5(d).
- Release artifacts: publish matching source revision and build instructions alongside binaries.

## Review checklist before first distribution

- Use the [P02 dependency inventory](evidence/m0/dependencies.md) as the starting point for the actual release's dependency and asset list.
- [x] Complete the dependency and asset inventory in #2.
- [x] Confirm all bundled dependencies are GPLv3-compatible. Every expression a release target reaches has a recorded decision in `THIRD_PARTY_NOTICES.md`.
- [ ] Add third-party notices and preserve upstream notices. `THIRD_PARTY_NOTICES.md` exists and is checked; it still has to be shipped with an artifact and reachable from the Legal surface.
- [ ] Implement the GPL legal-notice screen in native and Web interfaces. The native Settings page shows the copyright, warranty and full license text, and the Web footer shows the notice and links to the `/LICENSE` route; the Web footer links to the Rust notices and xterm.js licenses. Native notices remain open.
- [ ] Ensure each binary release has a corresponding source revision and build instructions. Nothing has been conveyed yet; [RELEASE.md](RELEASE.md#corresponding-source) records the procedure.
- [ ] Review platform-specific installation information obligations, including GPLv3 section 6 where applicable.

## Release verification

1. Identify the source commit, artifact digest, locked dependency versions, features and target. Check the final desktop archives/installers, Android package and Docker layers for compiled or bundled libraries, browser code, tools, fonts and icons. Record external system libraries and independently installed providers separately.
2. For source copies, preserve copyright, applicable license and warranty notices under §4. For modified source, record the changes and dates and apply the §5 terms to the combined covered work. Keep each third-party component's terms in its preserved notice and list the original notices in `THIRD_PARTY_NOTICES.md`.
3. For binaries, APKs, images and served client object code, publish the matching Corresponding Source through a §6-compliant method. Use an accessible source link alongside each download or image reference, tied to its digest. Include the source for the covered artifact, needed interface definitions and scripts controlling build and installation. Check applicable installation information for User Products and whether the distribution channel permits the recipient's GPL rights. A clean checkout of that source should reproduce the release inputs.
4. Native shell (#7) and Web client (#11) acceptance includes a keyboard- and touch-accessible **About / Legal** entry. Show the copyright and GPL rights, a way to view the full license and third-party notices, and one no-warranty notice in the Legal page footer. Check desktop and Android with network access disabled, and Web after initial load, in each supported language. Include this in [P24H evidence](evidence/p24/README.md). [RELEASE.md](RELEASE.md) and [the P23 evidence](evidence/p23/README.md#license-and-notice-evidence) track the open parts: native notices still need a Legal entry, and no artifact has been conveyed.

## Official references

- Slint license overview: https://github.com/slint-ui/slint/blob/master/LICENSE.md
- Slint GPLv3 text: https://github.com/slint-ui/slint/blob/master/LICENSES/GPL-3.0-only.txt
- GNU GPLv3: https://www.gnu.org/licenses/gpl-3.0.html
- SPDX identifier: https://spdx.org/licenses/GPL-3.0-only.html
- GPL FAQ: https://www.gnu.org/licenses/gpl-faq.html

This document records the project's licensing choice and engineering obligations. It is not legal advice.
