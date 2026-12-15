# Flux marketing playbook

Prepared December 15, 2026. These are planning materials, not published posts.
Review the release, install instructions, benchmark evidence, and channel rules
again before launching. Start with the [channel materials](launch-copy.md).

## The recommendation

Lead with **fast repeat dependency setup for Flutter and Dart**, backed by a
reproducible warm-cache benchmark. Use the shared pub cache and familiar project
files to explain adoption. Keep the script runner as a second benefit.

Do not lead with Rust, an unqualified speed multiplier, or the standalone Dart
interpreter. The first is an implementation detail for most app developers, the
second needs context, and the interpreter's limited compatibility needs more
explanation than a launch headline allows.

**First campaign goal:** recruit 10 developers to try Flux on disposable copies
of real, non-workspace projects and report what worked or broke. This is a target,
not a growth forecast. Optimize for useful feedback before star counts or ads.

## Positioning and reusable messaging

**Tagline:** Less waiting on repeat dependency setup.

**One sentence:** Flux is a native Flutter and Dart dependency manager and script
runner that uses the shared pub cache and writes pub-compatible project files.

**Suggested GitHub About description:**

```text
Native Flutter and Dart package manager and script runner. Shared pub cache, pub-compatible files, and fast repeat dependency setup. Written in Rust.
```

**Short pitch:**

> Try Flux when you want a shorter dependency command in your Flutter or Dart
> workflow. It talks to pub.dev directly, reuses compatible lockfiles and cached
> packages, and runs named project scripts from one native binary. Flux is
> pre-1.0, and workspaces and package publishing still use the SDK tools.

Always pair “Flux” with “Flutter and Dart” in titles and profile descriptions.
This keeps the product category clear without asking readers to recognize the
name alone. Call the command `flux`, the Cargo package `flux-pm`, and the
Homebrew formula `lynicis/tap/flux-cli`.

### Who to reach first

| Audience | Lead with | Ask for |
| --- | --- | --- |
| Flutter developers with non-workspace apps | Repeat dependency setup using their existing pub cache | A trial on a project copy and one compatibility report |
| Dart package and app maintainers | Native dependency commands and familiar lock/config files | Dependency-source and constraint edge cases |
| Tooling contributors interested in Rust | PubGrub, cache validation, atomic output, and archive verification | A focused reproduction, test, or contribution |

Do not target workspace-heavy teams as an initial adoption audience. Do not
promise faster CI before measuring the actual pipeline and its cache state.

## Evidence and claim boundaries

The source tree and public `master` matched commit `9c9ac47` during preparation.
GitHub's API reported release **v0.2.1**, published **December 13, 2026**. The
README's performance measurements are from **Flux 0.2.0**, not a fresh v0.2.1 run.

| Safe statement | Evidence | Boundary to preserve |
| --- | --- | --- |
| A native CLI resolves dependencies without calling `flutter pub` | [Command implementation](../../src/commands/install.rs), [project loading](../../src/commands/mod.rs) | Not a complete replacement for the Flutter or Dart SDK |
| Uses the shared pub cache and pub-compatible lock/config files | [README](../../README.md#dependency-sources), [package output](../../src/package_config.rs) | Do not claim identical solver choices or universal compatibility |
| Repeat runs can reuse a compatible lockfile and cached packages | [Install paths](../../src/commands/install.rs), [warm cache](../../src/warm.rs) | Cold downloads and changed dependency graphs are different workloads |
| Project scripts can live in `flux.yaml` or `pubspec.yaml` | [Scripts](../../README.md#scripts), [implementation](../../src/scripts.rs) | This is optional configuration, not required to try `flux get` |
| Offline get works with a matching lockfile and cached packages | [Offline documentation](../../README.md#offline) | It is not an offline way to fetch missing packages |
| Pre-1.0, no pub workspaces or publishing | [Limitations](../../README.md#limitations), [changelog](../../CHANGELOG.md) | Include these caveats near the trial instructions |

### Approved benchmark wording

> In the repository's local benchmark, `flux get` had a 4.07 ms median versus
> 773.89 ms for `flutter pub get`: the same 77-dependency app on Apple Silicon,
> with a warm pub cache, five measured runs after warmup, Flux 0.2.0,
> Flutter 3.50.3, and Dart 3.14.3. Results vary by hardware, SDK, and cache state.

Link the [benchmark table](../../README.md#benchmark) and
[reproduction harness](../../tests/benchmark.rs) whenever using the numbers.
The approximate 190x ratio describes this one warm-cache comparison. It does
not describe fresh downloads, all dependency solves, builds, or Flutter tests.

The standalone Dart test benchmark uses a small suite and a limited interpreter.
Do not advertise “108x faster Dart tests” as a general result. Flutter tests
delegate to `flutter test --no-pub`, not a faster replacement runner.

To refresh the evidence, run this from the repository with a Flutter SDK and
pub.dev access, then record the full output and environment:

```sh
FLUX_BENCHMARK_RUNS=20 cargo test --locked --release --test benchmark -- --ignored --nocapture
```

The harness creates a temporary app, but it can download packages into the
configured pub cache. Use a dedicated `PUB_CACHE` and `XDG_CACHE_HOME` for an
isolated campaign run. Label cold and warm measurements separately.

## Make the repository convert visits into trials

The current README already has installation commands, a benchmark GIF,
reproduction instructions, and limitations. GitHub already lists relevant
Flutter, Dart, Rust, CLI, package-manager, and script-runner topics. Keep those
assets rather than spending the first week rebuilding the repository page.

Before external promotion:

- [ ] Confirm the public README, downloadable release, and package-manager
  versions agree. Recheck package-manager availability rather than assuming a
  new GitHub release has propagated everywhere.
- [ ] Consider the About description above to explicitly include Dart.
- [ ] Keep the dependency benchmark prominent. Do not strip its qualifications
  to make the headline more dramatic.
- [ ] Put a clear next action next to the demo: try on a disposable project copy,
  inspect the diff, then report a result. Do not ask only for stars.
- [ ] Review the repository's social preview. If it needs a custom image, use
  the existing mascot with the text “Flux / Flutter + Dart dependency tooling /
  One native binary”. Avoid speed claims without room for the conditions.
  GitHub recommends 1280 x 640 pixels, PNG/JPG/GIF, under 1 MB.
- [ ] Keep the existing topics. Add `dependency-management` only if useful and
  accurate. Do not replace descriptive topics with unrelated trending tags.
- [ ] Make reporting easy through the existing
  [contribution guidance](../../CONTRIBUTING.md#reporting-bugs-and-requesting-features).

These are proposed public-setting changes, not changes made by this playbook.
No new landing page, paid ads, tracking SDK, or mailing-list gate is needed for
this first feedback campaign.

### Trial instructions to share

Use a disposable copy of a supported project. Keep the normal SDK installed for
this first trial, and retain the original project and lockfile for comparison.
Do not run these commands from the Flux source checkout expecting a Dart app.

```sh
# Install once, choosing the method appropriate for your machine.
brew install lynicis/tap/flux-cli
# Alternative for Rust 1.92+: cargo install flux-pm

# From the disposable Flutter or Dart project copy:
flux --version
flux get --dry-run
flux get
git diff -- pubspec.yaml pubspec.lock
```

Dry run skips project writes and hosted archive installation, but can contact
registries and touch caches. An actual get writes the lockfile and generated
package files. This is not a no-side-effects sandbox.

For a Flutter app, follow with the project's usual analyze, test, and build
checks. Report the Flux version, OS, SDK version, dependency sources, whether
the cache was warm, and any error or unexpected lockfile change. Never share
private registry tokens or proprietary manifests without permission.

## Two-week launch sequence

The dates below are a suggested schedule, not scheduled or sent messages. Move
them to match maintainer availability. Be present to handle feedback after each
public post rather than maximizing the number of simultaneous channels.

| Window | Action | Evidence to collect |
| --- | --- | --- |
| Dec 15-16, 2026 | Check install path, claims, demo, and trial instructions. Invite up to five relevant people individually if you already have a legitimate contact route. | Install friction and first compatibility reports |
| Dec 17-18 | Share a short demo on one social account you actually use. Ask for trials on non-workspace apps. | Useful replies, completed trials, common questions |
| Dec 19-21 | Write an original technical account for FlutterDev if appropriate under its rules. Share source and concrete implementation tradeoffs. | Developer questions and reproducible issues |
| Dec 22-24 | Consider Show HN only if not already submitted and the maintainer can personally explain the work and support trials. Otherwise defer. | Technical feedback, failed trial paths |
| Dec 25-28 | Fix the largest trial blocker and publish a brief, permission-respecting findings update on your own channel. | Resolved blockers and voluntary repeat use |

### Channel guardrails

- **Hacker News:** use [Show HN guidelines](https://news.ycombinator.com/showhn.html)
  and the [general guidelines](https://news.ycombinator.com/newsguidelines.html).
  The latter prohibit generated posts and AI-edited comments. The maintainer
  must independently write the submission and discussion. Share a runnable
  project, not a fundraiser. Do not solicit votes, comments, or submissions,
  automate posting, or delete and repost for visibility.
- **r/FlutterDev:** consult the [current rules](https://www.reddit.com/r/FlutterDev/about/rules.json)
  and pinned guidance immediately before posting. They require Flutter relevance
  and substantive content, favor link posts when appropriate, and reject
  AI-generated articles while allowing outlines. Use the outline in the channel
  materials to plan your own account, not as a disguised generated article.
- **Social accounts and direct outreach:** disclose that you maintain Flux,
  personalize drafts, ask for a specific trial, and avoid unsolicited bulk
  messages. Never invent endorsements or usage statistics.
- **Curated lists and newsletters:** approach them after useful real-project
  feedback exists. Follow each project's contribution rules and relevance
  requirements. Do not submit generic copy to many lists or pay for stars.

## Measure learning, not vanity

Keep a small private worksheet. Deduplicate people across channels and request
only information needed for troubleshooting. Stars and downloads are supporting
signals, not evidence that a project installed or a developer returned.

| Date/channel | Voluntary trial reports | Successful dependency setups | Blockers | Voluntary repeat-use reports | Next action |
| --- | ---: | ---: | --- | ---: | --- |
| Initial campaign | 0 | 0 | Not yet collected | 0 | Recruit first relevant testers |

The zeros initialize this campaign log, not a claim about existing users.
Aim for 10 completed trials, three actionable reports, and three voluntary
repeat-use reports. These are working goals, not promised conversion rates.

After two weeks, continue the channel that produced the most useful reports.
If visits produce no trials, simplify the install/first-run path. If trials fail,
fix compatibility before expanding promotion. If trials succeed but nobody
returns, ask what recurring task Flux would need to improve.

## Sources and maintenance

- Product behavior: [README](../../README.md), [CLI](../../src/main.rs),
  [install implementation](../../src/commands/install.rs),
  [release notes](../../CHANGELOG.md), and [benchmark harness](../../tests/benchmark.rs).
- Live release verification: GitHub API, `repos/lynicis/flux/releases/latest`,
  checked December 15, 2026. Repeat `gh api repos/lynicis/flux/releases/latest`
  before publishing version-specific copy.
- GitHub [topics documentation](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/classifying-your-repository-with-topics)
  and [social preview specifications](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/customizing-your-repositorys-social-media-preview).
- Community policies are linked in the channel guardrails. All were checked
  December 15, 2026 and may change.
