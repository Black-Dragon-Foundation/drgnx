# Writing good tests

Read this before you write or change a test, add a mock, or add a helper for tests.

A test exists to catch one specific break. Two rules govern all of this text:
1. Each test names the break that it catches.
2. Each test exercises the real thing.

When you write the test first and see it fail against the real code, you get both. The hub's red gate makes you see
the fail: a red row counts only when it ran and failed on an assertion.

## Rule 1: name the break

Before you write the body of a test, answer this: which change to the product code makes this test fail, and is that
change a bug or a decision?

A test earns its place when it catches a wrong branch, a missing side effect, a wrong argument, a boundary case, or a
broken contract.

**Find the expected values by hand.** Use literals and fixtures that you checked by hand. A table of cases, each with a
literal expected value, is the best shape. An expected value that the code under test (or its helpers) calculates
passes whatever that code does.
- Bad: the same builder makes the input and the expected value, so the two are always equal.
- Good: the expected value is a literal that you wrote, for example `tag:"urgent"`.

**No change detectors.** If only a decision can make a test fail (the value of a constant, the exact words of a message,
a private structure), the test fails on each redesign and never on a bug. Test the behaviour that depends on the
decision. Not "the retry limit is 5", but "a call that fails is tried 5 times, and a sixth try does not occur".

**Behaviour, not text.** A test that checks that a script, a skill or a configuration file contains a line proves only
that the source is the source. Run the script on known inputs. Check its outputs, its side effects or its exit code.

**Your code, not the framework.** Test the contract that your code makes at its edges: the route you register, the
query you send, the data you give. The framework's own behaviour is the test of its authors. If the framework surprised
you, write one narrow test that names your assumption. A constructor, a getter, a constant or a plain forward earns a
test only when it checks, changes, gives a default, derives, enforces or causes a side effect.

Before you write the body:
- Name the change to the product code that makes this test fail.
- If you cannot name one, design the test round a behaviour that you can see.
- If the answer is "the source text changed", run the artifact and check its effects.
- If only a decision can make it fail, test the behaviour that depends on the decision.
- Make sure that you found the expected value without the code under test. If not, use a literal.

## Rule 2: exercise the real thing

**The mock earns no assertions.** An assertion on a mock passes when the mock is there and fails when it is not. It
says nothing about the component. Check the real component's behaviour. If the mock is what you check, remove the mock
or remove the assertion.

**Mock only outside services.** Mock a service that you do not control and that is slow or costs money: an AI provider,
a remote API, a cloud. Anything inside the project: build the real thing and use it. When you are not sure, run the test
against the real code first and see what must happen.

**Mock at the right level.** Before you replace a method, learn each of its side effects. Mock the slow or outside
operation below them. Keep real what the test depends on.

**Make test doubles specific.** When the arguments, the number of calls or their order are part of the contract, check
them. A fake that accepts everything checks nothing. Give each branch (success, error, bad input) its own fixture, so
that the wrong branch cannot meet the expectation.

**Copy real data completely.** A mock response has the complete structure of the real one, with all its documented
fields. A partial mock passes while the integration breaks.

**Product code has product methods only.** A cleanup that only tests use goes in a test helper, never in the product
type. Ask: does only a test call this method? Does this type own the resource? If the answers are wrong, it is a test
helper.

**Real parts before complex mocks.** When the mock's setup is larger than the test, or the mock does not have the
methods of the real part, write an integration test with the real parts.

**Time and the home folder.** A test never sleeps for real time: use a virtual clock and move it. A test never reads or
writes the user's real home folder or configuration: use a temporary home.

## Tests go with the code

The cycle (a test that fails, the minimum code, the clean up) is what "complete" means. Ship the tests that the
behaviour needs and only those. A test that you write only for the process costs maintenance always.

## The mutation check

Before you finish, change the product code in your head. For each realistic change, at least one test must fail:
- a wrong constant or argument;
- the wrong branch;
- a missing state change or side effect;
- an empty or default return;
- no check for zero, empty, none, a caller with no permission, or bad input.

A change that no test catches shows behaviour with no protection, or a test that checks nothing. The plan's mutations
table turns the important ones into runs: the hub needs a run in which each mutation's row failed.

## Quick reference

| When you | Do |
|---|---|
| write a test | Name the break that it catches: a bug, not a decision. |
| make an expected value | Find it by hand. Never with the code under test. |
| test a script or a document | Run it, or test what reads it. Never search its text. |
| want to test a dependency | Test the contract at your edge, not its documented behaviour. |
| want to check a mock | Check the real component, or remove the mock. |
| are about to mock a method | Learn its side effects. Mock the slow or outside level. |
| make a mock response | Copy the real structure completely. |
| need a cleanup that only tests use | Put it in a test helper. |
| see the mock's setup grow | Write an integration test with real parts. |
| finish a test file | Do the mutation check. |

## Warning signs

- The setup and the assertion use the same object, so they are always equal.
- The test can fail only by a panic, a crash or a missing element.
- The test fails on each change that you intend, and never on a change by accident.
- The expected values are hidden in loops, builders or helpers.
- The test searches the source text, or checks that a removed name stays removed.
- The test still matters if only the framework stays.
- The test exists for coverage and checks no side effect or result.
- An assertion checks the mock, or fails when you remove the mock.
- Only test files call a method.
- The mock's setup is more than half the test, or you cannot say why the mock is necessary.
- You mock "to be safe".
