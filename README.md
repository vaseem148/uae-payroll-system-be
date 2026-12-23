# Ratib API

**Every number on a payslip can be worked out again by hand, and a paid month never changes.** Ratib (راتب, "salary")
is a payroll system for companies in the United Arab Emirates: exact decimal salary maths, allowances, overtime, leave
and pro-rata, end-of-service gratuity under the UAE Labour Law, WPS salary files (SIF), maker-checker payroll runs that
lock once paid, and payslip PDFs that explain every line. In English, and in Arabic when asked.

This repository is the backend: Rust, axum, PostgreSQL.
Web app (Rust and WebAssembly, Leptos): **[uae-payroll-system-fe](https://github.com/vaseem148/uae-payroll-system-fe)**

> The demo company "Qandeel Engineering & Facilities L.L.C.", its 120 people, their IBANs, Emirates IDs, labour cards
> and WPS numbers are made up. The identifiers have valid check digits and formats, and belong to nobody.
>
> **Not legal advice.** The statutory values below come from the sources named next to them; some could not be
> verified and are marked so. Check them with a lawyer or MOHRE before you pay real people with this.

[The problem](#the-problem) · [Proof](#proof) · [The rules](#the-rules) · [A run, step by step](#a-run-step-by-step) ·
[Architecture](#architecture) · [Quick start](#quick-start) · [The demo](#the-demo) · [Security](#security) ·
[Tests](#tests) · [Deploy](#deploy) · [Limits](#limits)

## The problem

Payroll is easy to get almost right. A joiner on the 17th, a sick leave that turns to half pay on its sixteenth day, two
hours of overtime on Eid, a salary advance, a raise that HR enters a month late: each is a small formula, and every
spreadsheet gets one of them wrong now and then. Then the money is in the bank, and nobody can say any more how a number
was made.

Ratib keeps three promises:

1. **Every line explains itself.** The engine is a pure function of the contract versions, attendance, leave, one-off
   items and the rule set in force. Every payslip line carries a tree: the formula with the numbers filled in, the
   inputs, and the rule with its source. The web app opens it when you click a number.
2. **The lines add up to the fils.** All money is `rust_decimal`, never a float. An hourly or daily rate and the days
   of a gratuity are rounded to four decimals, so that the numbers in an explanation are the numbers that were used;
   every amount is rounded half away from zero to 0.01 AED (when the contract changes inside a month, each part of the
   month is an amount of its own); net pay is the sum of the rounded lines.
3. **Paid is paid.** A run goes draft → calculated → in review → approved (by somebody else) → paid → locked.
   PostgreSQL itself refuses to change a locked run. A change that reaches a locked month becomes a correction that the
   next run pays as a difference, line by line. What a limit keeps out of one month's deductions is collected in the
   next ones.

## Proof

| Claim | Where |
| --- | --- |
| **One pure function** makes a payslip: same inputs, same lines, to the fils. Recalculating a run gives the same result and changes nothing | [`payslip.rs`](engine/src/payslip.rs), test `calculating_twice_changes_nothing` in [`runs.rs`](tests/api/runs.rs) |
| **Every line has its explanation**: formula, inputs, rule, source | [`explain.rs`](engine/src/explain.rs), [`golden.rs`](engine/tests/golden.rs) |
| **The amounts agree with a second calculator**, written in Python from the text of the law, day by day, sharing no code with the engine: 18 payslips and 7 final settlements, line by line to the fils | [`calculator.py`](engine/tests/by_hand/calculator.py), [`by_hand.rs`](engine/tests/by_hand.rs) |
| **Words come in both languages** (`{en, ar}`): names, labels, explanations, the rules' values in words ("25%", "15 days", "15 يومًا"), the journal's accounts, who did what in the audit log. What people type stays as they typed it; CSV and SIF files are in English | [`text.rs`](engine/src/text.rs), [`rules.rs`](engine/src/rules.rs) (`value_text`), tests `every_value_reads_in_words_in_both_languages`, `the_log_names_who_did_it_in_both_languages`, `recent_inputs_come_as_parts_for_the_app_to_word` |
| **Lines sum exactly to net pay**, for any contract, any month, any part month (property test) | [`props.rs`](engine/tests/props.rs), rounding in [`money.rs`](engine/src/money.rs) |
| **Every list shows what a salary consists of** (basic, allowances, overtime, the rest), divided in one place, and the parts always give the net pay | [`reports.rs`](src/reports.rs) (`Parts`), test `the_parts_of_every_payslip_and_every_run_give_the_net` |
| **Rules are data**: versioned rule sets with an effective date, each value with its source. The engine reads no statutory number from code. A rule set in the database is never edited, only followed by a new version (trigger) | [`rules.rs`](engine/src/rules.rs), [`0001_init.sql`](migrations/0001_init.sql) (`rule_sets_immutable`) |
| **Whoever prepared a month cannot approve it**: not the one who calculated or submitted it, and not anybody who changed one of its inputs (a contract, an item, a time sheet, a leave decision). Two approvals at the same moment approve once | [`runs.rs`](src/runs.rs) (`approve`, `run_makers`), tests in [`runs.rs`](tests/api/runs.rs) and [`contract.rs`](tests/api/contract.rs) |
| **Nobody changes their own pay**, HR included: contract, items, advances, time, exit, their own leave | [`runs.rs`](src/runs.rs) (`own_record`), test `nobody_changes_their_own_pay` |
| **A locked run never changes**, even by hand in SQL: triggers refuse updates of its payslips, lines, issues and files | [`0001_init.sql`](migrations/0001_init.sql) (`run_transition`, `run_is_open`), test `a_locked_run_never_changes` |
| **A raise back-dated into a locked month** is paid in the next run as `retro_*` lines with the difference per month | test `a_raise_back_dated_into_a_locked_month_is_paid_as_a_difference` |
| **A late change is paid once and never lost**: a second change to the same month, one that arrives after the calculation, a joiner or leaver entered after the month was locked, an overpayment larger than the cap | tests in [`changes.rs`](tests/api/changes.rs) |
| **Every read of a salary by somebody else is logged**: people, payslips, PDFs, registers, bank files, and also the places where pay shows in passing (the warnings of a run, amounts in the audit log, the cost of a department of one) | tests `every_way_to_somebodys_pay_is_in_the_log`, `reading_somebody_elses_salary_leaves_a_trace` in [`privacy.rs`](tests/api/privacy.rs) and [`people.rs`](tests/api/people.rs) |
| **The log is a hash chain with a kept end**: a row that is changed, removed or swapped by hand breaks it there, and the newest rows cannot go missing either | [`0003_audit_head.sql`](migrations/0003_audit_head.sql), [`audit.rs`](src/audit.rs), tests in [`audit.rs`](tests/api/audit.rs) |
| **Who may read and change what** is a table in the tests, checked against the API description: a new endpoint without a line in it fails the build | tests `who_may_read_what`, `the_auditor_and_an_employee_change_nothing` in [`privacy.rs`](tests/api/privacy.rs) |
| **WPS files are checked field by field** before they can be downloaded: IBAN check digits, routing codes, person ids, dates, totals, the control line | [`sif.rs`](engine/src/sif.rs), tests in [`sif.rs`](engine/src/sif.rs) and [`wps.rs`](tests/api/wps.rs) |
| **PDFs, letters and imports run in a job queue in PostgreSQL** (`FOR UPDATE SKIP LOCKED`): many workers take each job exactly once | [`jobs.rs`](src/jobs.rs), test `many_workers_take_each_job_exactly_once` |
| **Posted once**: the same one-off item in a month, the same advance, the same time entry, the same import file are refused by unique constraints, also when two requests arrive at the same moment | [`0001_init.sql`](migrations/0001_init.sql), [`error.rs`](src/error.rs), test `the_same_item_or_file_is_posted_once` |
| **A CSV file says which line is wrong** (the real line in the file, blank lines counted) and posts nothing until every line is right | [`imports.rs`](src/imports.rs), test `a_csv_file_says_which_line_is_wrong_and_posts_nothing_until_all_are_right` |
| **CSV exports are safe to open in a spreadsheet**: a cell that starts with `=`, `+`, `-` or `@` and is not a number gets a leading `'` | [`reports.rs`](src/reports.rs) (`csv_cell`), test `csv_files_are_safe_to_open_in_a_spreadsheet` |
| **The demo is never stale**: its open month is always the current UAE month, on every day of the year | [`plan.rs`](src/demo/plan.rs) (a test for every day from December 2026 to December 2029), [`fresh.rs`](src/demo/fresh.rs), [`demo.rs`](tests/api/demo.rs) |

## The rules

Two rule sets ship with the demo. `UAE-2025.01` is in force from 1 January 2025; `UAE-2026.06` from 1 June 2026, when the
new WPS resolution replaced the fifteen days of grace. A month is paid under the set in force on its last day; old
months keep their set. `GET /api/rules` returns them with every source, and every payslip line names the rule it used.

Status: **verified** = read in the official text or on an official UAE government page; **likely** = several consistent
secondary sources (law firms, newspapers), the official text could not be read; **unverified** = no official text that
settles it was found, or the text can be read in two ways; **policy** = a choice of the company, not a statutory value.
"Art." without a law is Federal Decree-Law No. 33 of 2021.

| Rule | Value | Source | Status |
| --- | --- | --- | --- |
| Normal hours | 8 a day, 48 a week | Federal Decree-Law No. 33 of 2021, Art. 17(1) | verified |
| Overtime | at most 2 hours a day; +25% of the basic hourly wage | Art. 19(1), 19(2) | verified |
| Overtime between 22:00 and 04:00 | +50% | Art. 19(3) | verified |
| Work on the rest day | the hours at the whole wage (basic and allowances) +50% of the basic wage (or a day off in lieu, not modelled) | Art. 19(4), Art. 1 | verified |
| Work on a public holiday | the same (or a day off in lieu, not modelled) | Art. 28(2), Art. 1 | verified |
| Hourly wage | the month's ÷ 30 ÷ 8 | Art. 67 (a month is 30 days), Art. 17(1) | verified |
| Daily basic wage (gratuity, leave encashment) | basic ÷ 30 | Art. 67 | verified |
| All deductions together | at most 50% of the wage | Art. 25(2) | verified |
| Fines, overpayments, court debts, damage | 5%, 20%, 25% of the wage, 5 days' wage | Art. 25(1) | verified |
| Loan and advance repayments | at most 20% a month | company policy; Art. 25(1)(a) sets no limit of its own below the 50% | policy |
| Debts of a leaver (loans, advances, overpayments, fines, damage) | taken from the final settlement, beyond the monthly caps | Art. 51(7), Cabinet Resolution No. 1 of 2022, Art. 29 | verified |
| Annual leave | 2 days a month after 6 months in the first year; 30 days a year after it; counted in calendar days, with the rest days and public holidays inside the leave | Art. 29(1), 29(7) | verified |
| Unused leave on exit | paid at the daily basic wage | Art. 29(9), Art. 67 | verified |
| Maternity | 45 days full pay, 15 days half pay, up to 45 more unpaid | Art. 30 | verified |
| Sick leave | per year of service: 15 days full pay, 30 half pay, then up to 45 unpaid; unpaid in probation, and those days do not use up the paid ones | Art. 31 | verified |
| Parental, bereavement, study | 5 working days; 5 days (spouse), 3 days (other close family); 10 days a year after 2 years of service | Art. 32 | verified |
| Gratuity | 21 days' basic wage a year for the first 5 years, 30 days after; part years pro rata; from one year of continuous service; unpaid absence does not count; not for UAE nationals (pension instead) | Art. 51 | verified |
| Gratuity cap | 24 months of basic wage | Art. 51(6) says "two years' wage"; with allowances the cap would be higher | unverified |
| Final dues | within 14 days | Art. 53 | verified |
| WPS until May 2026 | due on the 1st, late after 15 days, at least 80% of the wages | Ministerial Resolution No. 598 of 2022 | likely |
| WPS from June 2026 | due on the 1st, no grace, at least 85% paid on time | Ministerial Resolution No. 340 of 2026 | verified |
| Pension, GPSSA, insured from 31 Oct 2023 | 11% employee, 15% employer (government 2.5% within it below AED 20,000); salary AED 3,000 to 70,000 | Federal Decree-Law No. 57 of 2023; GPSSA | verified |
| Pension, GPSSA, insured before | 5% employee, 12.5% employer, 2.5% government; salary AED 1,000 to 50,000 | Federal Law No. 7 of 1999; GPSSA | verified |
| GPSSA contribution salary | the contract salary of January, or of the month of joining, for the whole year | GPSSA | verified |
| GPSSA part months | month of joining: in full; month of leaving: nothing (insured before 31 Oct 2023), in full (insured after) | GPSSA | verified; the last one unverified |
| Pension, Abu Dhabi Pension Fund | 11% / 15% (members from 1 Dec 2023), 5% / 15% before; salary AED 6,000 to 100,000 | Abu Dhabi Law No. 18 of 2023, Art. 15 | verified |
| Abu Dhabi Pension Fund, part months and raises within a year | by days, on the salary of the month | no public text found | unverified |
| Public holidays | the announced days of 2025 and 2026; for 2027 the fixed days and the expected Hijri days, marked "not confirmed"; later years forecast from the tabular Islamic calendar, also "not confirmed" | Cabinet Resolution No. 27 of 2024 | verified (2025, 2026) |
| Day basis for part months | calendar days of the month (working days and a fixed 30 are also built in) | company policy | policy |
| Variance that needs a reason | 10% against last month | company policy | policy |

The links of every source are in [`rules.rs`](engine/src/rules.rs). Holidays can be changed per year (`PUT /api/holidays`), because Hijri
dates depend on the moon sighting.

## A run, step by step

| From | To | Who | When |
| --- | --- | --- | --- |
| draft, calculated | calculated | HR | Calculate. 23 checks run on every payslip and on the whole run: errors (a month without a contract, a negative net pay, a missing or invalid bank account, and more) block; warnings (a change against last month, deductions held to the cap, overtime over the daily limit, and more) need a reason. A change to any input afterwards marks the run stale |
| calculated | in review | HR | Submit, once nothing is stale and every warning has its reason |
| in review | approved | finance, not a maker of the month | Approve |
| in review | calculated | finance | Send back, with a note |
| approved | calculated | finance | Reopen, with a note, as long as the bank confirmed no salary file of the run |
| approved | paid | finance | Make one SIF per establishment (Dubai, Abu Dhabi), import the bank's answer. Paid once every file is confirmed |
| paid | paid | finance | Salaries the bank rejected get a repayment file, after HR has entered the new bank account |
| paid | locked | finance | Lock. With salaries still unpaid only with a note on how they were paid |
| locked | | nobody | A change to a locked month becomes a correction for the next run. Somebody who left gets the difference in a last payslip; a correction that pays them nothing is closed by HR with a note |

While a run is approved or paid, changes to its month are refused with a message that says why (`run_approved`):
the run is reopened, or the change waits until it is locked and goes into the next run.

## Architecture

```mermaid
flowchart LR
  WEB["Web app<br/>Leptos, /api proxy"] -- "JSON, Bearer token" --> API["axum<br/>routes, roles"]
  API --> RUNS["runs, wps, leave,<br/>people, imports"]
  RUNS -- "inputs + rule set" --> ENGINE["ratib-engine<br/>pure functions"]
  ENGINE -- "lines + explanations" --> RUNS
  RUNS --> PG[("PostgreSQL<br/>triggers guard locked runs<br/>hash-chained audit log")]
  API -- "jobs" --> PG
  PG -- "FOR UPDATE SKIP LOCKED" --> WORKER["workers<br/>Typst PDFs, CSV imports"]
```

| Concern | Choice |
| --- | --- |
| Server | Rust (edition 2024, no `unsafe`, no `unwrap` outside tests), axum 0.8, tokio |
| Money | `rust_decimal`: AED with fils, rates to 4 places, documented rounding |
| Database | PostgreSQL 16, sqlx 0.9 with compile-checked queries (offline data in `.sqlx`) |
| Calculation | `ratib-engine`: no database, no clock, no I/O; golden and property tests |
| PDFs | Typst 0.15 as a library, with Noto Sans and Noto Naskh Arabic built into the binary |
| Jobs | a table and `FOR UPDATE SKIP LOCKED`; no Redis, no broker |
| API description | utoipa; `/api/docs`, and `ratib-api openapi` prints it for the web app's typed client |

```
engine/         the calculation: payslip, leave, gratuity, settlement, SIF, rules, explanations
migrations/     tables, constraints, triggers (locked runs, audit chain, rule versions)
src/
  runs.rs       the steps of a run, maker-checker, corrections
  payroll.rs    reads the inputs of a month and calls the engine
  wps.rs        salary files, bank answers, repayments, compliance
  leave.rs  imports.rs  reports.rs  documents.rs  pdf.rs  jobs.rs  audit.rs  auth.rs  users.rs  company.rs
  http/         routes by area
  demo/         the story of the company, written for today
devdb/          the local PostgreSQL for development and tests
templates/      Typst templates of the payslip and the letters
tests/api/      against a real PostgreSQL, a database per test
```

## Quick start

Needs [Rust](https://rustup.rs) 1.94 or newer (sqlx 0.9 needs it; built and tested with 1.100) and nothing else. The
first start downloads PostgreSQL 16 into `.pgdata` (port 55016), writes the demo company and serves on port 4016.

```bash
cargo run
```

Docs: http://localhost:4016/api/docs. Then start the [web app](https://github.com/vaseem148/uae-payroll-system-fe).
`.env.example` explains every setting.

```bash
cargo run -p ratib-devdb                       # only PostgreSQL, until Ctrl+C: the tests need it
cargo test --workspace                         # in a second terminal, while dev-db or the server runs
cargo clippy --workspace --all-targets -- -D warnings
cargo run --bin seed -- --yes                  # the demo again, from an empty schema (stop the API first)
cargo run -- openapi > ../ratib-web/openapi.json   # with the web app cloned next to it as ratib-web
```

Without the demo (`DEMO=false`, an own database), a company is set up once from a file, then accounts are added. An
account with the address of an employee belongs to that person; with the role `employee` there has to be one.

```bash
cargo run -- company company.example.json      # name, branches with their MOHRE and bank numbers, departments
RATIB_PASSWORD='a long password' cargo run -- user add hr@example.ae "Payroll Officer" hr
```

The tests take TEST_DATABASE_URL (any PostgreSQL 16 where they may create databases), or the local one on port 55016.

**Checked queries.** The `query!` macros compile against `.sqlx` (`SQLX_OFFLINE=true` in `.cargo/config.toml`), so
neither CI nor the Docker build needs a database. After changing a query or a migration, with the local database
migrated (start the server once, then stop it) and running (`cargo run -p ratib-devdb`), write the data again without `sqlx-cli`:

```bash
rm -rf .sqlx && mkdir .sqlx && cargo clean -p ratib-api
SQLX_OFFLINE=false DATABASE_URL=postgresql://postgres:local-only@127.0.0.1:55016/ratib \
  SQLX_OFFLINE_DIR="$PWD/.sqlx" cargo check --workspace --all-targets
```

## The demo

Qandeel Engineering & Facilities L.L.C. (made up): head office in Dubai, a branch in Abu Dhabi, 120 people of 12
nationalities in nine departments, four of them UAE nationals with a pension. Site staff rest on Friday, offices on
Saturday and Sunday. Fourteen months went through every step (calculated, reviewed, approved by the other person, paid through WPS,
locked); the current month is open, with the cases that make payroll hard:

- a joiner in the middle of the month, and a leaver with the final settlement (gratuity, leave encashment, last salary);
- overtime on a public holiday (when the month has had none yet, the time sheet of the last holiday comes in late and
  is paid as a difference);
- a sick leave that reaches half pay this month;
- a salary advance whose instalment is held to the company's limit on repayments, and one granted in the history;
- a promotion entered back-dated, paid as a difference;
- a month in the history whose salaries were paid late, and one where the bank rejected a salary that was paid again.

Leave looks like a real company's: everybody takes a main leave every year, back to the year they joined (up to 30
calendar days, never more than was earned, a few days carried on), so nobody carries years of leave never taken: at the
end of November the balances run from 0 to 53 days, 27 on average. At the end of the open month three people are away
and two requests wait for HR. Nobody is on a time sheet while on leave, and nobody decided on their own leave (the HR
manager's is decided by the HR officer).

| Sign in as | Email | Can |
| --- | --- | --- |
| HR | `aisha.rahman@qandeel.demo` (and `rohan.mehta@`) | prepare runs, people, contracts, leave, imports |
| Finance approver | `omar.haddad@qandeel.demo` (and `layla.mansour@`) | approve, WPS files, paid, lock |
| Employee | `priya.nair@qandeel.demo` | own payslips, leave, letters, what-if gratuity; she leads a team and decides on its leave |
| Auditor | `daniel.okafor@audit.demo` | read everything, nothing else |

The sign-in page has a button per role. The password of every demo account is `Ratib!demo2026`.

**Always today.** The story is written for a day: the open month is that day's month in the UAE, the history the
fourteen months before, and every fact of the open month lies before that day. The server writes it again

- at start, when the story was written for another day;
- at the turn of the month, at once;
- after 03:00 UAE time when the story is from yesterday (visitors may have changed it);
- when an earlier rebuild stopped half way (a `demo_state` row without `finished_at`).

Writing the story takes 6 to 17 seconds on a laptop, depending on what else it is doing. While it runs, every endpoint
except `/api/health` answers 503 `demo_rebuilding` with `Retry-After`, and requests that were under way finish first. It
only ever empties a database whose `demo_state` row says the demo wrote it; any other database is left alone, with an
error in the log. A free host that slept through the night catches up at its next start.

## Security

- Argon2id, at most four hashes at a time. Access tokens live 15 minutes; roles and the account are read from the
  database at every request, so a changed role or a switched-off account counts at once. The refresh token is an
  httpOnly cookie on `/api/auth`, exchanged at every use; using an old one again closes the session (for 30 seconds it
  still works, because two tabs that reload together both send it).
- 8 wrong passwords per account and address, and 40 per address, in 15 minutes, counted before the password is checked.
  Wrong passwords from one address do not lock the account for anybody else.
- Employees see only themselves: lists and reports answer 403, other people's records and payslips 404 (and their
  own payslip, on the screen or as a PDF, only once its run is approved). A team lead also sees the leave of the team,
  never its pay. Auditors read and never write.
- Account numbers are whole for HR and the owner, and in the salary files that go to the bank. Finance and auditors see
  them masked everywhere else; the letter that names the whole account is not theirs to open.
- Answers with data carry `Cache-Control: no-store`. The server's own log names the route of a request, without
  its ids and filters.
- Every request field has an upper limit: amounts up to AED 1,000,000, texts by field, lists, files (2,000,000 bytes,
  5,000 rows) and date ranges. The limits are in the API description and in the code, and the database checks amounts,
  hours, days and texts once more. Money is a string with at most two decimals; a JSON number is refused. Days are
  `YYYY-MM-DD`, "today" is the day in Dubai.
- A filter value or format that is not known (a status, a grouping, a file format, a limit out of range) is refused
  with 422, never ignored, and so is a parameter name that does not exist (`?fromat=csv`).
- `PRODUCTION=yes please` stops the start: a setting that cannot be read never falls back to the open development mode.
  With `PRODUCTION=true` the server needs `JWT_SECRET` and `WEB_ORIGINS` over https (the refresh cookie is `Secure`
  because of it), and the demo is off unless `DEMO=true`.
- Errors are RFC 9457 problem details with a stable `code`, without inner details. While the database does not answer,
  that is 503 `unavailable`, and the server carries on by itself when it is back.

## Tests

189 tests in the last full run (`cargo test --workspace`, four threads, Windows 11, local PostgreSQL 16), all passing:
61 in the engine (27 unit, 25 golden, 8 property-based, one against the second calculator), 14 unit tests of the server,
114 API tests. The API tests took under three minutes after compiling, on a laptop that was compiling other things too.

- **Golden examples** in [`golden.rs`](engine/tests/golden.rs), each number worked out in a comment of the test: a full
  month, a joiner's part month, overtime at night, on a rest day and on a public holiday, the overtime limit, sick leave
  moving from full to half pay and unpaid in probation, unpaid absence, an advance under both caps, a UAE national's
  pension with its limits and part months, a leaver's final settlement with debts, a contract change in the month, the
  three day bases, a correction of a locked month, the variance check. Gratuity, leave and maternity bands have their
  own examples in the engine's modules.
- **A second calculator** ([`calculator.py`](engine/tests/by_hand/calculator.py), standard library only) works out 18
  payslips and 7 settlements day by day from the text of the law and writes [`cases.json`](engine/tests/by_hand/cases.json);
  [`by_hand.rs`](engine/tests/by_hand.rs) compares every line of the engine with it.
- **Properties** ([proptest](https://proptest-rs.github.io/proptest/), 400 cases each) in
  [`props.rs`](engine/tests/props.rs): gratuity grows with service and never passes the cap, and nationals get none;
  part months are bounded, exact and monotonic; lines always add up to net pay; deductions stay within the caps; leave
  accrual only grows and has a ceiling; built salary files validate; IBAN check digits catch every single wrong digit.
- **SIF**: built files pass their own validation; each broken field is found; the bank answer must match the file.
- **API tests** against real PostgreSQL, each with its own database cloned from a demo template: who may read and change
  what, every way to somebody's pay in the log, refused requests, lost and repeated jobs, maker-checker (also for
  whoever changed an input), two approvals at once, lock enforcement, retro differences (also of joiners and leavers
  entered late, and of changes after the calculation), wrong entries taken back, a new bank account for a rejected
  salary, reopen, repayment, lock with a note, leave decisions, limits and withdrawal, corrections, double posting, CSV
  line numbers, a day of at most 24 hours in the form and in a file, dates as the web app sends them, limits, filters in
  and out, sign-in limits by address, roles that change, PDFs in English and Arabic (identifiers kept left to right
  inside Arabic text), words in both languages (journal, audit log, rules, a person's recent inputs as parts), the job
  queue, the audit chain, leave balances that look like a real company's, a leaver's request that can only be rejected,
  the parts of every salary in every list, and the demo written for New Year's Day, the end of Ramadan, a leap day and
  the last day of a month (nobody on a time sheet while on leave, nobody deciding on their own leave, nobody with more
  leave than earned, every payslip and every run the sum of its lines).
- **The demo plan** for every day from 1 December 2026 to 31 December 2029.

## Deploy

`render.yaml` describes a free web service (Docker, Frankfurt) with a PostgreSQL elsewhere, for example Neon.

1. `DATABASE_URL`: the direct address of the database. A pooled one (at Neon, a host with `-pooler`) is refused:
   notifications and session locks do not work through it.
2. `WEB_ORIGINS`: the address of the web app, `https://…` without a path.
3. `JWT_SECRET` is generated by Render. `DEMO=true` writes the demo company and keeps it current.

The web app calls the API through its own `/api` rewrite, so the refresh cookie stays first-party.

## Limits

- **Never deployed yet.** GitHub Actions is set up to build the Docker image and to start it once on an empty database;
  it has not run on a server so far.
- **Not legal advice**, and not checked by a payroll professional. The values marked unverified or likely above are the
  weakest part: the gratuity cap read as 24 months of basic wage, the pension of a national's last month, the part
  months of the Abu Dhabi Pension Fund, the WPS rules before June 2026.
- The Hijri holidays from 2027 on are expected dates (2027) or forecast with the tabular Islamic calendar (later),
  which can be a day or two off the date that is announced after the moon sighting. HR confirms or moves them per year
  (`PUT /api/holidays`).
- Days off in lieu instead of overtime pay, unlimited contracts' notice periods, part-time contracts, free zone rules,
  and the end-of-service savings schemes that some employers use instead of gratuity are not modelled.
- Overtime hours are taken as HR enters them. Not checked: the 144 hours in three weeks of Art. 19(1), the working day
  that is two hours shorter in Ramadan, and shift workers, whom Art. 19(3) leaves out of the night premium.
- Annual leave counts calendar days, parental and study leave working days. A company whose contracts give working days
  of annual leave changes `annual_leave.counts_days_off` in a new version of the rule set; there is no page for it.
- Maternity leave ends at the 105 days of Art. 30. Ratib does not ask for the medical certificate that the last 45 need,
  and has no kind of leave for the 30 further paid days for a child with a disability.
- Hours are checked against the 24 hours of a day (all kinds of work together), not against the hours of the contract.
- A back-dated raise does not change the pension contributions of the locked months: the contribution salary is the one
  of January.
- The journal books the salaries, deductions and pensions of a run. Provisions for gratuity and leave are in the
  liability report and are not booked.
- The bank confirmation is simulated: the file format of a real bank's answer differs from bank to bank.
- Error messages (the `title` and `detail` of a problem) are in English; each problem has a stable `code` that an app
  can put into words. The lines of a rejected import or salary file come in both languages. The Arabic name of the
  person in an audit row comes from their account as it is now; the English one is the one kept in the row and its
  hash.
- One installation is one company. Without the demo, the company comes from a file, the first account from
  `FIRST_USER_EMAIL`, further accounts from the command line, and the rule sets are added at start. There is no setup
  page and no page for managing accounts.
- The chain of the audit log shows what was done to the log, not who could have done it: whoever owns the database can
  write the whole chain again. `GET /api/audit/verify` gives the hash at its end; an auditor who keeps it elsewhere can
  tell.
- The demo's audit log starts again whenever the story is written again: that is the only path that empties the log,
  and it runs only with `DEMO=true` on a database that the demo wrote.
- On Render behind Vercel, all visitors may share the address of the proxy, so the limit per address counts them
  together. The limit per account and address does too.

## License

[MIT](LICENSE). Noto Sans and Noto Naskh Arabic: SIL Open Font License ([`fonts/OFL.txt`](fonts/OFL.txt)).
