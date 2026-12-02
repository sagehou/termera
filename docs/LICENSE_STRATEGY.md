# License strategy

## Approved project direction

**Termera source-code license: Apache License 2.0 (accepted by repository owner).**

**Slint framework license: Royalty-free Desktop, Mobile, and Web Applications License, with required Slint attribution (accepted in principle; written confirmation is a release/distribution gate).**

This is the best fit for Termera's current direction if the project intends to remain a permissively licensed open-source project while retaining the option of commercial distribution and forks.

### Why Apache-2.0 for Termera source

- Permissive use, modification, redistribution, and commercial use.
- Explicit patent grant and contributor patent provisions.
- Clear NOTICE and attribution mechanism for third-party notices.
- Compatible with the MIT-licensed Ghostty VT dependency.
- Allows downstream forks and integrations without imposing source disclosure on their entire product.

MIT is also viable, but Apache-2.0 provides a more explicit patent grant, which is useful for a project integrating networking, protocol, and infrastructure functionality.

### Why Slint Royalty-free rather than GPLv3

Slint currently offers three licensing routes:
- GPLv3 for applications distributed as GPLv3-compatible open-source works.
- Royalty-free for desktop, mobile, and Web applications, including proprietary applications, subject to Slint attribution.
- Paid commercial licensing for proprietary use cases and embedded systems.

Using Slint under GPLv3 would require distributed Termera application binaries to be under GPLv3. That is a poor fit if we want Termera source under Apache-2.0 and want downstream users to retain permissive redistribution options.

The Slint Royalty-free license is specifically offered for desktop, mobile, and Web applications and allows the application source to use a permissive license such as Apache-2.0. It requires the prescribed Slint attribution. It does not cover embedded systems, which are not currently in Termera's target scope.

### Important distinction

The repository's Apache-2.0 license governs Termera's own source code. It does not replace or remove the separate license obligations for Slint or other third-party dependencies. The distributed application must include the required third-party notices and Slint attribution.

## Conditions before committing LICENSE

The repository owner has accepted Apache-2.0 for Termera source and the Slint Royalty-free route in principle. This is not permission to add LICENSE or distribute binaries yet. The remaining conditions below are mandatory.

1. Obtain written confirmation from Slint that the Royalty-free license applies to Termera's exact distribution model, including desktop, Android, and the Docker-hosted Web client.
2. Confirm whether external contributors, maintainers, CI users, and people doing UI design/testing need individual Slint licenses under the current pricing terms. Do not assume the public wording is self-explanatory.
3. Confirm the Slint attribution method required for native applications and Web deployment.
4. Complete the dependency inventory and verify all selected dependencies are compatible with Apache-2.0 distribution.
5. Decide whether any future embedded deployment is in scope. If it is, revisit Slint licensing before implementation.

If Slint's Royalty-free terms are unsuitable, the alternatives are:
- Use Slint under GPLv3 and distribute Termera under GPL-3.0-only (after confirming the full dependency and distribution model).
- Purchase an appropriate Slint commercial license if permissive source licensing without attribution or proprietary distribution becomes a requirement.
- Re-evaluate the UI framework only if neither Slint licensing route is acceptable.

## Proposed repository files after approval

- `LICENSE`: Apache License 2.0.
- `NOTICE`: Termera copyright and third-party attributions as required.
- `THIRD_PARTY_NOTICES.md`: shipped dependency and asset license summary.
- Slint attribution in the native About dialog and Web About/Credits page, following Slint's current license terms.

## Official references

- Slint licensing FAQ: https://slint.dev/faqs
- Slint license file: https://github.com/slint-ui/slint/blob/master/LICENSE.md
- Slint pricing and licensing comparison: https://slint.dev/pricing
- Slint translation guide: https://docs.slint.dev/latest/docs/slint/guide/development/translations/
- GitHub repository licensing guidance: https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/licensing-a-repository
- Apache-2.0 and GPL compatibility: https://www.apache.org/licenses/GPL-compatibility

This is an engineering recommendation, not legal advice. The repository owner has selected the recommended direction. Slint's written clarification and dependency review remain mandatory before adding LICENSE or distributing builds.
