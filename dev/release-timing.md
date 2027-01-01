# Release timing for rozi 0.6.1 and 0.6.2

On 31 December 2026 the first draft run started at 00:08:28 UTC. The final publication
workflow completed at 04:42:31 UTC. **4 h 34 min 03 s** includes the failed 0.6.0 attempt.
The successful tag took **1 h 27 min 38 s**. GitHub published the assets at 04:39:54,
before the final crates.io job finished.

## Where the time went

The table uses elapsed time. PR CI and release previews ran together, so only the longer
run contributes to each PR row. The time between workflows includes local checks, review,
merging and tagging. The GitHub timestamps cannot separate those activities.

| Phase | UTC | Elapsed |
| --- | --- | ---: |
| [Draft](https://github.com/tui-lipan/rozi/actions/runs/52867837490) through opening #710 | 00:08:28–00:19:21 | 10m53s |
| #710 [preview](https://github.com/tui-lipan/rozi/actions/runs/52869359889) and [CI](https://github.com/tui-lipan/rozi/actions/runs/52869359855) | 00:19:21–01:32:46 | 73m25s |
| Merge, [master CI](https://github.com/tui-lipan/rozi/actions/runs/52879442597), tag push | 01:32:46–01:54:27 | 21m41s |
| [v0.6.0 rejected](https://github.com/tui-lipan/rozi/actions/runs/52882179915) | 01:54:27–01:55:20 | 53s |
| Prepare 0.6.1, repeat local checks and open #711 | 01:55:20–02:04:41 | 9m21s |
| #711 [preview](https://github.com/tui-lipan/rozi/actions/runs/52883474374) and [CI](https://github.com/tui-lipan/rozi/actions/runs/52883474369) | 02:04:41–02:58:35 | 53m54s |
| Merge, [master CI](https://github.com/tui-lipan/rozi/actions/runs/52890372917), tag push | 02:58:35–03:14:53 | 16m18s |
| [v0.6.1 packages, retry, signing and publication](https://github.com/tui-lipan/rozi/actions/runs/52892368832) | 03:14:53–04:42:31 | 87m38s |

### Why the tag waited

- The source and notes checks finished at 03:15:36. The [Windows CLI job](https://github.com/tui-lipan/rozi/actions/runs/52892368832/job/163747540615)
  finished last at 03:45:32. Its 19m14s Cargo build was followed by another 10m01s for
  the launcher. Enabling the launcher feature in the second invocation recompiled rozi.
- All three installers depended on the entire CLI matrix. The [Windows installer job](https://github.com/tui-lipan/rozi/actions/runs/52892368832/job/163759765973)
  built Desktop in 22m59s, then spent 12m31s building the desktop launcher from the root
  workspace on another runner. The job finished at 04:22:40. The two launcher commands
  alone took 22m32s. Linking the launchers still costs time when the library build is shared.
- GitHub canceled the Intel-targeted Mac installer at 04:00:35 after 15m03s without a runner.
  Both Mac targets use Apple Silicon runners. The automatic retry began at 04:22:54, once
  the other jobs finished. The replacement runner started at 04:28:01 and finished at 04:38:04.
  That added 15m24s beyond Windows. Adding the first canceled wait again would double count it.
- Signing took 35s, GitHub publication 52s and crates.io 2m15s. With scheduling gaps this
  final stretch took 4m27s. Earlier successful tags also needed retries, including
  [0.5.2](https://github.com/tui-lipan/rozi/actions/runs/51992322744) (88m18s, three attempts)
  and [0.5.1](https://github.com/tui-lipan/rozi/actions/runs/51514688067) (69m54s, two attempts).

## Why validation failed

1. **Draft.** The first attempt emitted an empty Security section. Three retries each missed
   different required links. The script deleted the output before retrying, the writer lacked
   read access to it and the prompt told it to start over. The writer can now repair its last
   draft. Validation and human review still apply.
2. **Tag.** The PR description check covered the previous release through the base of #710.
   The squash message repeated the three migrations under a nonempty Breaking changes heading.
   That made #710 itself require a Compatibility link even with a chore title. The tag validator
   saw the extra commit and refused to publish. The new PR check models that squash and the
   master check reads the committed message before a tag is needed. A local replay using the
   PR bodies and the published release list as of the incident rejected #710 and accepted #711
   in both checks.
3. **Scheduled verification.** The [28 December health run](https://github.com/tui-lipan/rozi/actions/runs/52342294375)
   gave both products' archives to the CLI verifier. It rejected a desktop archive as unlisted.
   The shared verification script checks the two signed manifests separately. This was
   independent of the tag failure.

## What the packaging previews measured

The workflow changes in [#715](https://github.com/tui-lipan/rozi/pull/715) triggered full
previews. A version-only PR skips this work. The tag still needs it.

- In the [first preview](https://github.com/tui-lipan/rozi/actions/runs/52984787588),
  both Windows builds finished within 23m20s of kickoff. The installer took 1m32s once
  started, but waited for the last Mac build until 73m15s after kickoff. The installer
  matrix waits for both build matrices, so a shortage on one platform delays all three.
- In a [later preview](https://github.com/tui-lipan/rozi/actions/runs/53006134180/attempts/1),
  both Windows builds finished within 28m51s. GitHub canceled the two Mac desktop builds
  after 34m02s and 41m06s without assigning either a runner. Neither job ran a single step.

These are unsigned previews. They measure build overlap and queue delays. They cannot
establish the time to publish a signed release.

## Budget proposed after 0.6.1

A tenfold improvement means **27m24s from draft to publication**. The following is a model
using the successful attempt's job times, with no runner shortages. Measure it on a live run
before treating it as a result.

| Phase | Basis | Approximate budget |
| --- | --- | ---: |
| Draft and local verification | First preparation window | 11 min |
| Version-only PR | Last non-Mac CI job on #711 finished after 12m43s. Skip preview packaging. | 13 min |
| Merge and master checks | #711 through tag push | 16 min |
| Tag | About 23 min for the slower parallel build, plus setup, artifact transfers, installers and 4m27s for publication | 30–35 min |
| Total | No second release attempt | 70–75 min |

The build and installer split in #715 requested two extra Mac runners on tags and full previews.
A delayed runner can erase the expected benefit. Record time to assignment and cancellations
for both waves. The tag uses only artifacts produced by that run and keeps the full master CI,
ABI, smoke, installer, signing and provenance checks.

For a 27-minute target, measure a separate pilot with reserved Mac capacity and faster Windows
builders. Budget 5 minutes for preparation, 5 for PR checks, 12 for concurrent master CI
and packaging, and 5 for publication. Overlap would require a change in release policy.
Build unprivileged candidates on the exact merged SHA, validate their notes and provenance,
and keep signing gated on successful master CI, matching tag, source and artifact digests.
Never promote PR binaries. The current patch keeps these stages sequential. The observed
23-minute Windows desktop compile alone exceeds that pilot's build budget.

## What happened on 0.6.2

On 1 January 2027 the [draft](https://github.com/tui-lipan/rozi/actions/runs/53145180608)
started at 13:29:14 UTC. [PR CI](https://github.com/tui-lipan/rozi/actions/runs/53146335855)
took 4m50s and [master CI](https://github.com/tui-lipan/rozi/actions/runs/53146973558)
took 24m42s. The [tag workflow](https://github.com/tui-lipan/rozi/actions/runs/53149784719)
ran from 14:10:24 to 14:59:09, **48m45s** including the retry. Draft through publication took
**1h29m55s**.

The Windows builds finished within 20m12s of the tag. Both Mac desktop builds waited about
five minutes for runners and finished last. The installer jobs became eligible at 14:38:02.
The Intel DMG finished at 14:39:10 and the MSI at 14:39:35. GitHub cancelled the
[ARM64 job](https://github.com/tui-lipan/rozi/actions/runs/53149784719/job/164596133742)
at 14:53:04 without assigning a runner. Its retry took 1m31s on a runner and finished at
14:54:55. That left signing waiting **15m20s** after the other installers finished.

The workflow now requests one Mac for both DMGs and keeps the builds parallel. With the
first Mac's start time and both measured job durations, the DMGs would have finished at
14:40:41, saving about 14 minutes. This estimate depends on runner availability. When both
runners start immediately, sequential packaging can take longer, especially with notarization.
For the next tag compare the time from the last build finishing to all installers finishing.

## Repeat the measurement

Use the GitHub CLI from the repository. Record the draft, PR, master CI and tag run IDs.
Use all attempts, since the latest attempt alone can hide a runner shortage.

```bash
run=52892368832
metadata=$(gh api "repos/{owner}/{repo}/actions/runs/$run")
jq '[.created_at,.updated_at,.run_attempt]' <<<"$metadata"
for attempt in $(seq 1 "$(jq .run_attempt <<<"$metadata")"); do
  gh api "repos/{owner}/{repo}/actions/runs/$run/attempts/$attempt/jobs?per_page=100" \
    --jq '.jobs[] | [.id,.name,.created_at,.started_at,.completed_at,.conclusion] | @tsv'
done
```

Deduplicate job IDs carried forward from earlier attempts. For a cancellation with no runner
and no steps, inspect the check annotations. Use the job log to split steps that call Cargo twice.
