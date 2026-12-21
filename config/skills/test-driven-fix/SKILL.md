---
name: Test-Driven Fix
description: Reproduce a bug with a failing test before patching and verify the same test passes after.
tags: [coding, debugging, tdd]
---

# Test-Driven Fix

1. **Reproduce first:** Run or write the smallest test demonstrating the failure before editing production code.
2. **Fix root cause:** Apply the minimal fix rather than masking symptoms.
3. **Verify after:** Re-run the same test and confirm `exit_code=0`.
