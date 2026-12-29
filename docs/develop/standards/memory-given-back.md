# Memory given back

A program gives memory back when its work ends. A large work that runs again and again must not leave more memory each
time, and what the allocator keeps free must stay small. The check is a set of tests, and each test is a **row**.

## The check

`raun::memory::given_back(b, &owners, leaves, |round| { ... })` measures the test's own process (nextest runs each test
in its own process), by bytes: no clock and no wait.

- One warm round runs first. It fills the caches and makes what lives as long as the process. What the allocator has
  given out after it is the **base**.
- Eight more rounds follow. Each does the same work with new data, at least 4 MiB of it, and ends all that it started.
- **Still held**: what the allocator has given out is at most the base, 4 MiB and what the row says must stay. A row
  writes a cost for each item that stays (3 KiB for each ended job), never a measured growth.
- **Only kept**: a `malloc_trim` takes at most 32 MiB off the process's own memory.

A failure names which limit broke, the growth, what was only kept, and the three largest owners with their growth
([`draugr::heap::Owners`](../hub.md)). The check finds a leak of 512 KiB or more in each round. It reads what glibc's
allocator has given out, so it says nothing on musl or macOS; there the work runs and no limit is checked.

A test of the check itself (in `raun::memory`) adds each fault on purpose: keeping some of each round, keeping the data
of one round, and freeing memory in a shape that the allocator keeps. Each fault must fail its own limit, and a clean
work must pass.

## The rows

| Part | Test | The work |
|---|---|---|
| jobs service | `leidangr`, `many_ended_checks_give_their_memory_back` | ended checks, each with an artifact list of its own |
| jobs service | `leidangr`, `a_check_with_a_large_log_gives_its_memory_back` | a check's log of 6 MiB, read |
| jobs service | `leidangr`, `many_ended_jobs_stay_within_their_memory` | a store of 7,500 ended jobs with their own lists |
| jobs service | `leidangr`, `the_lists_read_neither_test_rows_nor_artifact_lists` | the list of checks and the list of jobs, with the rows and lists taken out of the file |
| every service | `draugr`, `a_process_that_grew_much_gives_its_free_pages_back_once` | 200 MiB of small blocks freed, then the trim at the end of a call |
| hub | `holl`, `many_overlays_edited_and_ended_give_their_memory_back` | overlays edited, ended and their history read |
| search process | `holl`, `a_closed_project_gives_its_memory_back` | a project indexed, asked with many hits and closed |
| editor | `app`, `a_large_file_closed_gives_its_memory_back` | a file of 100 MB opened, drawn and closed |

`holl`'s `every_service_of_the_hub_has_rows_of_the_memory_check` names the rows of each service of the hub with a
`match` that has no `_` arm, so a new service does not compile until it names its rows, and it fails when a named test
does not exist.

**A list reads only what it shows.** The list of checks reads verdicts and times, never the test rows; the list of jobs
reads each record without its artifact lists (`blobs::decode_job_bare`). What a service still allocates for a large
work goes back at the end of the call: `draugr::heap::trim_if_grown` trims when the private memory grew by 64 MiB since
the last trim.

A row is about bytes, so give it few and large things. A debug build takes its time for each definition of a file: the row
of the search process has definitions of about 2 KiB, not 70,000 short ones in each round.

**A new binary that is not a service of the hub is not covered.** Add its rows here and in a test of its own.

## When a row fails

Repair the part that holds the memory: a thing that ended is not kept (the store on disk is the truth), and no timer or
cache is added. Do not raise a limit. A row that shows a new leak that is large gets a task with the figures.
