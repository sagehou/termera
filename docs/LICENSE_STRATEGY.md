# License strategy

## Approved decision

**Termera source code: GNU General Public License v3.0 only (SPDX: `GPL-3.0-only`).**

**Slint framework: GNU GPLv3 option.**

The repository owner has selected GPL-3.0-only for Termera. The root `LICENSE` file now contains the unmodified GNU GPL version 3 text. This project does not grant "or later" rights.

Slint's official licensing documentation states that the Slint framework can be used under GPLv3 at no cost for open-source applications on desktop, mobile, Web, and embedded platforms. Slint also explains that an application's own files may use GPL-compatible licenses. Termera chooses to use GPL-3.0-only consistently for its own code.

## Why GPL-3.0-only

- It is an explicit, established open-source license supported by Slint.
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

Use the Slint framework under the GPLv3 option documented by the upstream project. No Royalty-free license or paid developer seat is required for this GPLv3 use, according to Slint's published licensing model.

Slint's repository contains multiple license categories. The framework, documentation, examples, and third-party assets may not all share the same license. Review the actual license metadata for every Slint component or asset that is copied or redistributed. Preserve its required notices.

## Repository files and implementation requirements

- `LICENSE`: full GNU GPL version 3 text (present).
- Source files: use SPDX identifier `GPL-3.0-only`.
- `THIRD_PARTY_NOTICES.md`: add before the first distributable build, listing bundled dependencies/assets and their original licenses.
- Application About / Legal screen: display copyright, warranty disclaimer, GPL rights notice, and a direct way to view the full license, satisfying GPLv3 section 5(d).
- Release artifacts: publish matching source revision and build instructions alongside binaries.

## Review checklist before first distribution

- [ ] Complete the dependency and asset inventory in #2.
- [ ] Confirm all bundled dependencies are GPLv3-compatible.
- [ ] Add third-party notices and preserve upstream notices.
- [ ] Implement the GPL legal-notice screen in the native and Web interfaces.
- [ ] Ensure each binary release has a corresponding source revision and build instructions.
- [ ] Review platform-specific installation information obligations, including GPLv3 section 6 where applicable.

## Official references

- Slint license overview: https://github.com/slint-ui/slint/blob/master/LICENSE.md
- Slint GPLv3 text: https://github.com/slint-ui/slint/blob/master/LICENSES/GPL-3.0-only.txt
- GNU GPLv3: https://www.gnu.org/licenses/gpl-3.0.html
- SPDX identifier: https://spdx.org/licenses/GPL-3.0-only.html
- GPL FAQ: https://www.gnu.org/licenses/gpl-faq.html

This document records the project's licensing choice and engineering obligations. It is not legal advice.
