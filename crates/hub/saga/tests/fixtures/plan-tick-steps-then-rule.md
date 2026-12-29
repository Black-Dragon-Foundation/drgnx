### Task 2: dead workflows, actions and docs out

**Status:** open — waits for P1

**Files:**
- Delete `.github/actions/sccache/` and every `uses:` of it.
- Modify `docs/develop/ci.md`. It still describes the old era:
  - remove "The tiers workflow", "Joint rounds" and "Parallel files";
  - add "What runs where" and "How main moves" (Task 9's rule, marked as coming).
- The user, on the host: turn off the default setup, since `codeql.yml` replaces it (D8). `S0 spike` is in no tree,
  so its entry goes once the host drops it.

- [ ] **Checks:** `grep -rn 'sccache\|test-packages\|drgnx-tiers' .github docs` prints
  nothing. `docs.sh check` passes.
- [ ] **Red:** the grep finds them on the base.
- [ ] **Code:** one commit (`ci: sccache and the old docs out; what runs where`).

---

## Wave 2 — macOS on CI

**Base:** rel at P2. **Runs:** one seeded-red dispatch and one green dispatch, plus batched fix
rounds if the green is red. Each round goes out as soon as the previous one ends.

