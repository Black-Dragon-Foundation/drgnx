# Writing good tests

- A test names the behaviour, not the function: "a second claim with overlapping paths is refused".
- A test fails first, on an assertion with a wrong value. A compile error is not a red.
- One test, one reason to fail. Assert the value, not that something ran.
- Never weaken a test to make code pass. A test you must change after red shows up to the reviewer, flagged.
- Time is a virtual clock. A test never sleeps. A test never touches the user's home.
- Mock only an outside service. If something inside needs a mock, build the real thing first.
