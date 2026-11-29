---
description: Ship the current change to main and into Seb's hands, gated on the checks CI requires
argument-hint: "[what is being shipped]"
---

Ship $ARGUMENTS. Done means Seb is running the build, not that a PR is open or merged.

1. **Access.** Confirm you can push to this repo (`git push --dry-run origin HEAD`). If you can't, stop and say exactly what failed. Never leave work only on a local disk.
2. **Preflight.** Run `bash scripts/preflight.sh`. Fix anything it reports. On Linux it runs rustfmt and the script tests and says the macOS job is left to CI. If it lists missing tools on a Mac, ask for all of them in one question.
3. **Push early.** Commit, push the branch and open a draft PR if there isn't one. Push every commit after this.
4. **Read the checks.** The required checks are rustfmt, Smoke test script and macOS (CEF backend). Wait for all three with `gh api repos/{owner}/{repo}/commits/{sha}/check-runs`. If one fails, read its log (the smoke test's table is at the end of the step) before saying why, and fix it. Never call red work done.
5. **Merge.** When all three are green, mark the PR ready and merge it yourself (squash). Seb never presses merge. Never merge red. If main itself is red, fix main first.
6. **Into Seb's hands.** After the push to main goes green, CI uploads the release bundle as `Rings-macOS`. On Seb's Mac run `bash scripts/install-latest.sh`, which installs it to /Applications with nothing to compile. Build on his Mac only if this can't work, and then list every install once, up front.
7. **Look.** Launch it on his Mac and check it opens: the process is up and a window is showing. CI's runner is an older macOS than his, so this is the last real check.
8. **Report.** One or two lines: what he can open now. Anything left for him goes on the task.

Ask Seb only for what needs his hands or is a one-way door (production deploys, DNS, credentials, spend). Don't run CPU-heavy grep or rg on his Mac. Name things, not ticket numbers.
