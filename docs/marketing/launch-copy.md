# Flux launch copy and author prompts

Prepared December 15, 2026. Drafts only. Nothing has been posted or sent.
Personalize before publishing, verify release/install availability again, and replace every bracketed placeholder. Disclose your relationship to Flux in the post or accompanying profile/context. If you add text to a short post, recheck its length. Do not imply personal experience, authorship, motivation, or results you cannot substantiate.

## Message and evidence guardrails

- Lead with a native dependency CLI for Flutter and Dart: direct pub API resolution, shared pub cache, pub-compatible lockfile and package configuration. Named project scripts are a secondary benefit. Evidence: [README](../../README.md), [dependency sources](../../README.md#dependency-sources), [scripts](../../README.md#scripts).
- Release context: v0.2.1, released December 13, 2026. See [changelog](../../CHANGELOG.md#021---2026-12-13) and [release](https://github.com/lynicis/flux/releases/tag/v0.2.1). Do not call it a release from today.
- Pre-1.0, with possible breaking changes. Workspaces and publishing are not supported. Use the SDK tools for those workflows. See [limitations](../../README.md#limitations).
- Optional benchmark evidence: the README reports a local Flux 0.2.0 measurement on Apple Silicon with Flutter 3.50.3 and Dart 3.14.3, 77 dependencies, a warm pub cache, and five measurements after warmup. Median `flux get`: 4.07 ms. Median `flutter pub get`: 773.89 ms. This is not a fresh v0.2.1 benchmark, an independent benchmark, a cold-cache result, or a universal speedup. Link the [full methodology and table](../../README.md#benchmark) whenever using the numbers.
- Do not advertise broad Dart interpreter or `package:test` compatibility, SDK-free Flutter support, or faster Flutter tests. Flutter tests delegate to the SDK. The standalone interpreter supports a limited subset only. See [running tests](../../README.md#running-tests).

## X: short post

Copy only the paragraph below, not this heading. Fits within 280 characters including the literal repository URL. No benchmark claim needs squeezing into this post.

Flux is a native dependency CLI for Flutter and Dart. It resolves via the pub API, shares the pub cache, and writes pub-compatible files. Pre-1.0; no workspaces or publishing yet. Try it on a disposable project: https://github.com/lynicis/flux

## Bluesky: short post

Flux is a native Flutter/Dart dependency CLI: direct pub API resolution, shared pub cache, and pub-compatible files. Named project scripts too. Pre-1.0, without workspaces or publishing. Source and setup: https://github.com/lynicis/flux

## Mastodon: technical post

Flux is an open-source native dependency CLI for Flutter and Dart. It resolves packages through the pub API rather than invoking flutter pub, reuses the pub cache, and writes pub-compatible lockfiles and package configuration. It also runs named project scripts.

Pre-1.0: no workspace or publishing support. Try it on a disposable project and report compatibility issues with a minimal reproduction.

https://github.com/lynicis/flux

#Flutter #Dart #Rust

## LinkedIn: ready-to-personalize draft

Flux is a native dependency CLI for Flutter and Dart, implemented in Rust.

It resolves dependencies directly through the pub API, shares the existing pub cache, and writes pub-compatible lockfiles and package configuration. Named project scripts are included in the same binary.

The performance angle is repeat dependency work. The README's local Flux 0.2.0 benchmark measured a 4.07 ms median for flux get versus 773.89 ms for flutter pub get on one Apple Silicon app with 77 dependencies and a warm cache, using five runs after warmup. Those numbers describe that setup, not every project or a new v0.2.1 measurement. Full conditions and results are in the repository README.

Flux is pre-1.0, and workspaces and publishing remain out of scope. The current release is v0.2.1, published December 13, 2026.

If this workflow fits a project you maintain, try it in a disposable checkout first. A minimal reproduction of an incompatible dependency graph would be especially useful feedback.

Source, installation, benchmark details, and limitations: https://github.com/lynicis/flux

[Add one specific, true sentence about your relationship to the project and why you are sharing it. Do not invent a creator story.]

## Personal email outreach: template, not sent

**Subject:** Flux: a native Flutter/Dart dependency CLI for [specific workflow]

Hi [name],

[One sentence about a real shared context or a specific public project/workflow. Remove this line if you cannot personalize it honestly.]

I wanted to share Flux, an open-source native dependency CLI for Flutter and Dart. It resolves through the pub API, reuses the pub cache, and writes pub-compatible files. It also runs named project scripts.

[Explain, from actual knowledge, why this might be relevant to the recipient. Avoid assuming they have performance problems.]

It is pre-1.0 and does not support workspaces or publishing, so a disposable checkout is the right place to evaluate it. Would you be interested in trying the dependency workflow and sharing any compatibility issues? No obligation, and no need to reply if it is not relevant.

Source and setup: https://github.com/lynicis/flux

Thanks,
[name and accurate project relationship]

Send only to appropriate recipients after personal review. Do not bulk-send, fabricate familiarity, request upvotes, or add people to a mailing list.

## Hacker News: author-only preparation checklist

**No generated submission title, post, or comment is supplied here. Write all HN text yourself, without AI rewriting or polishing. Do not paste or paraphrase these materials into HN.**

The [HN guidelines](https://news.ycombinator.com/newsguidelines.html) prohibit generated submission text and generated or AI-edited comments. The [Show HN rules](https://news.ycombinator.com/showhn.html) require something personally worked on that people can try, and generally exclude routine release announcements. Recheck both before submitting.

Private factual prompts for the human author, not posting copy:

- Eligibility: have you personally worked on Flux, is it ready to try, and can you be present to discuss it? Is this a first substantive project introduction rather than merely the v0.2.1 update? Check any prior submission before choosing Show HN.
- Title: independently write a plain factual title. If eligible for Show HN, follow its required title prefix. No proposed title is provided here.
- Destination: choose the runnable project/repository, not a signup page or a launch article.
- Actual motivation: what concrete dependency-management problem did you encounter, and what did you personally build? Supply only your own experience.
- Technical details to verify: direct pub API use, PubGrub resolution, compatible-lockfile reuse, derived warm-cache state, archive checksums, and shared-cache interoperability. Consult [architecture guidance](../../AGENTS.md) and implementation rather than guessing.
- Evidence to understand before discussing: exact warm-cache benchmark conditions, cache versus solving paths, and why the timings cannot establish universal performance.
- Limitations to understand: pre-1.0, no workspaces or publishing, and narrow standalone interpreter support. Do not frame Flux as a replacement for the Flutter SDK.
- Demonstration: personally verify a disposable-project install and get workflow before submission. Know how to return to the SDK tools.
- Participation: answer in your own words, including all follow-ups. No automated posting, coordinated votes/comments, or deletion and reposting for visibility.

## r/FlutterDev: human-authored outline only

**Write the title and every sentence yourself. This is an outline, not a submission draft. Do not reuse the generated social or LinkedIn copy as a Reddit article.**

The [community rules](https://www.reddit.com/r/FlutterDev/about/rules.json) allow outline assistance but reject AI-generated articles. They also require direct Flutter relevance and prefer link posts where possible. These rules do not guarantee acceptance. Recheck them and the posting UI before submitting.

Suggested structure for your own preparation:

1. **Flutter relevance:** explain a concrete Flutter dependency workflow, not generic Rust tooling or an app advertisement. Identify your real role in the project.
2. **Format:** prefer a link post to the open-source repository when its existing documentation supplies the content. Independently write a factual title. If additional technical discussion is warranted, author it yourself rather than duplicating the linked README.
3. **Specific engineering insight:** select one mechanism you understand, such as lockfile reuse versus solving or preserving package configuration when unchanged. Explain its tradeoff from implementation knowledge.
4. **Reproducible evidence:** if discussing speed, include the benchmark environment and warm-cache conditions, identify Flux 0.2.0 as the measured version, and link the methodology. Do not lead with an unqualified 190x claim.
5. **Compatibility boundaries:** pre-1.0, no workspaces or publishing, normal Flutter SDK still needed for Flutter work. Avoid general Dart/test compatibility claims.
6. **Useful discussion:** decide which concrete compatibility feedback would inform development. Reply personally, without generated article text. Do not ask for votes or coordinate engagement.

## Before any publication

- [ ] Confirm every factual claim against the linked repository sections and current release.
- [ ] Test the install route you intend to recommend on the relevant platform.
- [ ] Personalize placeholders and disclose your relationship accurately.
- [ ] Keep benchmark conditions adjacent to any numerical claim.
- [ ] Recheck channel rules. HN and FlutterDev require the human-authored approach above.
- [ ] Review final text and submit manually only if appropriate. This document authorizes no posting, outreach, or account actions.
