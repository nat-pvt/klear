## Summary

<!-- Describe what this PR changes and why. -->

Closes #

## Type of Change

- [ ] `feat`: New feature
- [ ] `fix`: Bug fix
- [ ] `perf`: Performance / latency / resource optimization
- [ ] `refactor`: Internal code refactoring
- [ ] `docs`: Documentation update
- [ ] `ci` / `chore`: CI/CD, tooling, or maintenance

## Checklist

- [ ] PR title follows Conventional Commits (`<type>(<scope>): <summary>`)
- [ ] `cargo fmt --all -- --check` passes
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes
- [ ] `cargo test --workspace` passes
- [ ] If DSP / APO code changed: verified **zero heap allocations**, **zero blocking locks**, and **no `unwrap()`/`panic!()`** on the real-time audio path
- [ ] If UI / tray code changed: verified background footprint (`< 6 MB RAM`, `0% GPU` when closed)
- [ ] This PR was assisted by AI tools and has been reviewed and tested by me
