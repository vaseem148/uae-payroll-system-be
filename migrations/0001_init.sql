-- Ratib: UAE payroll. Money is numeric(14,2) AED; a period is the first day of its month.
-- Rules that must hold even when somebody writes SQL by hand are triggers and checks here, not only code.

CREATE TABLE company (
    id smallint PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    name text NOT NULL,
    name_ar text NOT NULL,
    trade_licence text NOT NULL,
    address text NOT NULL,
    address_ar text NOT NULL
);

CREATE TABLE branches (
    id uuid PRIMARY KEY,
    code text NOT NULL UNIQUE,
    name text NOT NULL,
    name_ar text NOT NULL,
    emirate text NOT NULL,
    -- A WPS file is per establishment: the MOHRE number and the bank that pays.
    establishment_id text NOT NULL UNIQUE CHECK (establishment_id ~ '^[0-9]{13}$'),
    bank_name text NOT NULL,
    bank_routing_code text NOT NULL CHECK (bank_routing_code ~ '^[0-9]{9}$'),
    bank_iban text NOT NULL
);

CREATE TABLE departments (
    id uuid PRIMARY KEY,
    code text NOT NULL UNIQUE,
    name text NOT NULL,
    name_ar text NOT NULL,
    cost_centre text NOT NULL
);

CREATE TABLE employees (
    id uuid PRIMARY KEY,
    employee_no text NOT NULL UNIQUE,
    name text NOT NULL CHECK (char_length(name) BETWEEN 2 AND 120),
    name_ar text NOT NULL CHECK (char_length(name_ar) BETWEEN 2 AND 120),
    email text NOT NULL UNIQUE CHECK (char_length(email) <= 200),
    phone text NOT NULL CHECK (phone ~ '^\+9715[0-9]{8}$'),
    nationality text NOT NULL CHECK (nationality ~ '^[A-Z]{2}$'),
    uae_national boolean NOT NULL DEFAULT false,
    gender text NOT NULL CHECK (gender IN ('female', 'male')),
    birth_date date NOT NULL,
    branch_id uuid NOT NULL REFERENCES branches,
    department_id uuid NOT NULL REFERENCES departments,
    manager_id uuid REFERENCES employees,
    job_title text NOT NULL CHECK (char_length(job_title) BETWEEN 2 AND 120),
    job_title_ar text NOT NULL CHECK (char_length(job_title_ar) BETWEEN 2 AND 120),
    person_id text NOT NULL UNIQUE CHECK (person_id ~ '^[0-9]{14}$'),
    labour_card_no text NOT NULL CHECK (labour_card_no ~ '^[0-9]{5,12}$'),
    emirates_id text NOT NULL UNIQUE CHECK (emirates_id ~ '^784-[0-9]{4}-[0-9]{7}-[0-9]$'),
    join_date date NOT NULL,
    probation_end date,
    last_day date,
    exit_reason text CHECK (char_length(exit_reason) <= 200),
    pension_scheme text,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK (last_day IS NULL OR last_day >= join_date),
    CHECK (pension_scheme IS NULL OR uae_national)
);
CREATE INDEX employees_manager ON employees (manager_id);

-- Versions of a contract follow each other without gaps or overlaps; a version is never changed afterwards.
CREATE TABLE contracts (
    id uuid PRIMARY KEY,
    employee_id uuid NOT NULL REFERENCES employees,
    version integer NOT NULL,
    effective_from date NOT NULL,
    effective_to date,
    basic numeric(14, 2) NOT NULL CHECK (basic > 0 AND basic <= 1000000),
    housing numeric(14, 2) NOT NULL DEFAULT 0 CHECK (housing >= 0 AND housing <= 1000000),
    transport numeric(14, 2) NOT NULL DEFAULT 0 CHECK (transport >= 0 AND transport <= 1000000),
    other numeric(14, 2) NOT NULL DEFAULT 0 CHECK (other >= 0 AND other <= 1000000),
    rest_days smallint[] NOT NULL DEFAULT '{6}',
    air_ticket_annual numeric(14, 2) NOT NULL DEFAULT 0 CHECK (air_ticket_annual >= 0 AND air_ticket_annual <= 1000000),
    note text NOT NULL DEFAULT '',
    created_by uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (employee_id, version),
    CHECK (effective_to IS NULL OR effective_to >= effective_from)
);

CREATE TABLE bank_accounts (
    employee_id uuid PRIMARY KEY REFERENCES employees,
    bank_name text NOT NULL,
    iban text NOT NULL,
    routing_code text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE users (
    id uuid PRIMARY KEY,
    email text NOT NULL UNIQUE,
    name text NOT NULL,
    name_ar text NOT NULL,
    roles text[] NOT NULL CHECK (roles <@ ARRAY['hr', 'finance', 'employee', 'auditor'] AND cardinality(roles) > 0),
    employee_id uuid UNIQUE REFERENCES employees,
    password_hash text NOT NULL,
    disabled_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE refresh_tokens (
    id uuid PRIMARY KEY,
    family uuid NOT NULL,
    user_id uuid NOT NULL REFERENCES users,
    token_hash bytea NOT NULL UNIQUE,
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX refresh_tokens_family ON refresh_tokens (family);

CREATE TABLE rate_limits (
    key text PRIMARY KEY,
    window_start timestamptz NOT NULL,
    hits integer NOT NULL
);

-- Statutory values as versioned documents. A version is never edited: a change is a new version.
CREATE TABLE rule_sets (
    id text PRIMARY KEY,
    effective_from date NOT NULL UNIQUE,
    document jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE holidays (
    day date PRIMARY KEY,
    name text NOT NULL,
    name_ar text NOT NULL,
    -- Dates of the Hijri calendar follow the moon and are announced shortly before.
    hijri boolean NOT NULL DEFAULT false,
    confirmed boolean NOT NULL DEFAULT true
);

CREATE TABLE leave_requests (
    id uuid PRIMARY KEY,
    employee_id uuid NOT NULL REFERENCES employees,
    kind text NOT NULL CHECK (kind IN ('annual', 'sick', 'maternity', 'parental', 'bereavement', 'study', 'unpaid')),
    start_date date NOT NULL,
    end_date date NOT NULL,
    days integer NOT NULL CHECK (days > 0 AND days <= 366),
    status text NOT NULL CHECK (status IN ('pending', 'approved', 'rejected', 'cancelled')),
    reason text NOT NULL DEFAULT '' CHECK (char_length(reason) <= 300),
    decided_by uuid REFERENCES users,
    decided_at timestamptz,
    decision_note text NOT NULL DEFAULT '' CHECK (char_length(decision_note) <= 300),
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK (end_date >= start_date)
);
CREATE INDEX leave_requests_employee ON leave_requests (employee_id, start_date);

CREATE TABLE imports (
    id uuid PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('time', 'items')),
    file_name text NOT NULL CHECK (char_length(file_name) <= 200),
    content text NOT NULL CHECK (octet_length(content) <= 2000000),
    -- SHA-256 of the content: the same file is applied once (a double click, or the same file sent again).
    content_hash text NOT NULL,
    status text NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'applied', 'rejected', 'failed')),
    rows integer NOT NULL DEFAULT 0,
    problems jsonb NOT NULL DEFAULT '[]',
    created_by uuid REFERENCES users,
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);
CREATE UNIQUE INDEX imports_once ON imports (kind, content_hash) WHERE status IN ('queued', 'applied');

CREATE TABLE time_entries (
    id uuid PRIMARY KEY,
    employee_id uuid NOT NULL REFERENCES employees,
    work_date date NOT NULL,
    kind text NOT NULL CHECK (kind IN ('overtime', 'night_overtime', 'rest_day', 'public_holiday', 'unpaid_absence')),
    hours numeric(5, 2) NOT NULL DEFAULT 0 CHECK (hours >= 0 AND hours <= 16),
    note text NOT NULL DEFAULT '' CHECK (char_length(note) <= 200),
    import_id uuid REFERENCES imports,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (employee_id, work_date, kind)
);

-- Earnings and deductions outside the contract. One-off: one period; recurring: from a period, maybe to one.
CREATE TABLE pay_items (
    id uuid PRIMARY KEY,
    employee_id uuid NOT NULL REFERENCES employees,
    category text NOT NULL CHECK (category IN ('bonus', 'commission', 'allowance', 'reimbursement', 'other_earning', 'advance', 'loan',
                                              'overpayment', 'fine', 'damage', 'court_debt', 'other_deduction')),
    label text NOT NULL CHECK (char_length(label) BETWEEN 2 AND 80),
    label_ar text NOT NULL CHECK (char_length(label_ar) BETWEEN 2 AND 80),
    amount numeric(14, 2) NOT NULL CHECK (amount > 0 AND amount <= 1000000),
    start_period date NOT NULL CHECK (extract(day FROM start_period) = 1),
    end_period date CHECK (end_period IS NULL OR extract(day FROM end_period) = 1),
    recurring boolean NOT NULL DEFAULT false,
    import_id uuid REFERENCES imports,
    created_by uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK (end_period IS NULL OR end_period >= start_period)
);
CREATE INDEX pay_items_employee ON pay_items (employee_id, start_period);
-- The same one-off item twice in a month is a double posting (a double click, an import sent twice).
CREATE UNIQUE INDEX pay_items_once ON pay_items (employee_id, start_period, category, label, amount) WHERE NOT recurring;

CREATE TABLE advances (
    id uuid PRIMARY KEY,
    employee_id uuid NOT NULL REFERENCES employees,
    principal numeric(14, 2) NOT NULL CHECK (principal > 0 AND principal <= 1000000),
    instalment numeric(14, 2) NOT NULL CHECK (instalment > 0 AND instalment <= principal),
    first_period date NOT NULL CHECK (extract(day FROM first_period) = 1),
    granted_on date NOT NULL,
    note text NOT NULL DEFAULT '' CHECK (char_length(note) <= 200),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (employee_id, first_period)
);

CREATE TABLE payroll_runs (
    id uuid PRIMARY KEY,
    period date NOT NULL UNIQUE CHECK (extract(day FROM period) = 1),
    status text NOT NULL CHECK (status IN ('draft', 'calculated', 'in_review', 'approved', 'paid', 'locked')),
    rule_set_id text REFERENCES rule_sets,
    inputs_hash text,
    -- Something the run depends on changed after it was calculated. Submitting and approving wait for a recalculation.
    stale boolean NOT NULL DEFAULT false,
    headcount integer NOT NULL DEFAULT 0,
    gross numeric(14, 2) NOT NULL DEFAULT 0,
    deductions numeric(14, 2) NOT NULL DEFAULT 0,
    net numeric(14, 2) NOT NULL DEFAULT 0,
    employer_cost numeric(14, 2) NOT NULL DEFAULT 0,
    created_by uuid REFERENCES users,
    created_at timestamptz NOT NULL DEFAULT now(),
    calculated_by uuid REFERENCES users,
    calculated_at timestamptz,
    calculations integer NOT NULL DEFAULT 0,
    submitted_by uuid REFERENCES users,
    submitted_at timestamptz,
    approved_by uuid REFERENCES users,
    approved_at timestamptz,
    returned_note text NOT NULL DEFAULT '',
    paid_by uuid REFERENCES users,
    paid_at timestamptz,
    paid_on date,
    locked_by uuid REFERENCES users,
    locked_at timestamptz,
    -- Why a run was locked with salaries the bank did not pay (paid outside WPS, for example).
    unpaid_note text NOT NULL DEFAULT '' CHECK (char_length(unpaid_note) <= 300),
    version integer NOT NULL DEFAULT 0,
    -- Maker-checker: whoever prepared a run cannot approve it.
    CONSTRAINT approver_is_someone_else CHECK (
        approved_by IS NULL OR (approved_by IS DISTINCT FROM submitted_by AND approved_by IS DISTINCT FROM calculated_by)
    )
);

-- Everybody who changed what a month's payslips depend on, or calculated or submitted its run: none of them may approve it.
CREATE TABLE run_makers (
    period date NOT NULL CHECK (extract(day FROM period) = 1),
    user_id uuid NOT NULL REFERENCES users,
    first_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (period, user_id)
);

CREATE TABLE payslips (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES payroll_runs,
    employee_id uuid NOT NULL REFERENCES employees,
    inputs_hash text NOT NULL,
    gross numeric(14, 2) NOT NULL,
    deductions numeric(14, 2) NOT NULL,
    net numeric(14, 2) NOT NULL,
    employer_cost numeric(14, 2) NOT NULL,
    fixed numeric(14, 2) NOT NULL,
    variable numeric(14, 2) NOT NULL,
    days_employed integer NOT NULL,
    days_unpaid integer NOT NULL,
    from_date date NOT NULL,
    to_date date NOT NULL,
    -- The whole result of the engine: lines with their explanation trees, issues, days, WPS parts.
    document jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (run_id, employee_id),
    CHECK (net = gross - deductions)
);
CREATE INDEX payslips_employee ON payslips (employee_id);

-- The lines once more, flat, for reports and the journal.
CREATE TABLE payslip_lines (
    payslip_id uuid NOT NULL REFERENCES payslips ON DELETE CASCADE,
    seq integer NOT NULL,
    code text NOT NULL,
    section text NOT NULL CHECK (section IN ('earning', 'deduction', 'employer')),
    label text NOT NULL,
    amount numeric(14, 2) NOT NULL,
    carried numeric(14, 2) NOT NULL DEFAULT 0,
    source_id text,
    PRIMARY KEY (payslip_id, seq)
);
CREATE INDEX payslip_lines_source ON payslip_lines (source_id) WHERE source_id IS NOT NULL;

CREATE TABLE run_issues (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES payroll_runs ON DELETE CASCADE,
    employee_id uuid REFERENCES employees,
    severity text NOT NULL CHECK (severity IN ('error', 'warning')),
    code text NOT NULL,
    message jsonb NOT NULL,
    reasons jsonb NOT NULL DEFAULT '[]',
    -- The same issue after a recalculation keeps its acknowledgement; a different one needs a new reason.
    fingerprint text NOT NULL,
    acknowledged_by uuid REFERENCES users,
    acknowledged_at timestamptz,
    ack_reason text NOT NULL DEFAULT '',
    UNIQUE (run_id, fingerprint)
);

-- A change that reaches into a locked month. The next run pays the difference; locking it settles the correction.
CREATE TABLE corrections (
    id uuid PRIMARY KEY,
    employee_id uuid NOT NULL REFERENCES employees,
    period date NOT NULL,
    reason text NOT NULL,
    created_by uuid REFERENCES users,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- Paid by this run (set when the run is locked), or closed by HR with a note when no run can pay it.
    settled_run_id uuid REFERENCES payroll_runs,
    closed_by uuid REFERENCES users,
    closed_at timestamptz,
    close_note text NOT NULL DEFAULT '' CHECK (char_length(close_note) <= 300),
    CHECK (settled_run_id IS NULL OR closed_at IS NULL)
);
CREATE UNIQUE INDEX corrections_open ON corrections (employee_id, period) WHERE settled_run_id IS NULL AND closed_at IS NULL;

CREATE TABLE wps_files (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES payroll_runs,
    branch_id uuid NOT NULL REFERENCES branches,
    file_name text NOT NULL UNIQUE,
    content text NOT NULL,
    total numeric(14, 2) NOT NULL,
    records integer NOT NULL,
    problems jsonb NOT NULL DEFAULT '[]',
    valid boolean NOT NULL,
    current boolean NOT NULL DEFAULT true,
    -- salary: the month's file; repayment: the salaries the bank rejected, sent again.
    purpose text NOT NULL DEFAULT 'salary' CHECK (purpose IN ('salary', 'repayment')),
    created_by uuid REFERENCES users,
    created_at timestamptz NOT NULL DEFAULT now(),
    confirmation text,
    confirmed_at timestamptz,
    value_date date,
    paid_count integer NOT NULL DEFAULT 0,
    rejected_count integer NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX wps_files_current ON wps_files (run_id, branch_id) WHERE current AND purpose = 'salary';

CREATE TABLE wps_payments (
    wps_file_id uuid NOT NULL REFERENCES wps_files,
    employee_id uuid NOT NULL REFERENCES employees,
    amount numeric(14, 2) NOT NULL,
    paid boolean NOT NULL,
    value_date date NOT NULL,
    reference text NOT NULL,
    PRIMARY KEY (wps_file_id, employee_id)
);
CREATE INDEX wps_payments_employee ON wps_payments (employee_id);

-- A queue of work in PostgreSQL: workers take jobs with FOR UPDATE SKIP LOCKED.
CREATE TABLE jobs (
    id uuid PRIMARY KEY,
    kind text NOT NULL,
    payload jsonb NOT NULL,
    status text NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'running', 'done', 'failed')),
    attempts integer NOT NULL DEFAULT 0,
    max_attempts integer NOT NULL DEFAULT 3,
    run_after timestamptz NOT NULL DEFAULT now(),
    locked_at timestamptz,
    locked_by text,
    result jsonb,
    error text,
    created_by uuid REFERENCES users,
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);
CREATE INDEX jobs_ready ON jobs (run_after) WHERE status = 'queued';

CREATE TABLE documents (
    id uuid PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('payslip', 'salary_certificate', 'salary_transfer_letter')),
    employee_id uuid NOT NULL REFERENCES employees,
    payslip_id uuid REFERENCES payslips,
    lang text NOT NULL CHECK (lang IN ('en', 'ar')),
    file_name text NOT NULL,
    bytes bytea NOT NULL,
    sha256 text NOT NULL,
    created_by uuid REFERENCES users,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX documents_employee ON documents (employee_id, created_at DESC);

-- The audit log: append only, every row hashed together with the hash of the row before it.
CREATE TABLE audit_log (
    seq bigint PRIMARY KEY,
    at timestamptz NOT NULL,
    actor_id uuid,
    actor_name text NOT NULL,
    actor_role text NOT NULL,
    action text NOT NULL,
    entity text NOT NULL,
    entity_id text NOT NULL DEFAULT '',
    subject_employee uuid,
    details jsonb NOT NULL DEFAULT '{}',
    prev_hash bytea NOT NULL,
    hash bytea NOT NULL
);
CREATE INDEX audit_log_entity ON audit_log (entity, entity_id);
CREATE INDEX audit_log_subject ON audit_log (subject_employee) WHERE subject_employee IS NOT NULL;

CREATE FUNCTION audit_payload(
    p_seq bigint, p_at timestamptz, p_actor uuid, p_name text, p_role text, p_action text, p_entity text,
    p_entity_id text, p_subject uuid, p_details jsonb
) RETURNS bytea LANGUAGE sql IMMUTABLE AS $$
    SELECT convert_to(concat_ws(E'\x1f',
        p_seq::text,
        to_char(p_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
        coalesce(p_actor::text, ''), p_name, p_role, p_action, p_entity, p_entity_id,
        coalesce(p_subject::text, ''), p_details::text), 'UTF8')
$$;

CREATE FUNCTION audit_append(
    p_actor uuid, p_name text, p_role text, p_action text, p_entity text, p_entity_id text, p_subject uuid,
    p_details jsonb
) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    last_seq bigint;
    last_hash bytea;
    new_at timestamptz := clock_timestamp();
BEGIN
    -- One writer at a time, so that the chain has no fork. Held until the end of the transaction.
    PERFORM pg_advisory_xact_lock(7240116);
    SELECT seq, hash INTO last_seq, last_hash FROM audit_log ORDER BY seq DESC LIMIT 1;
    last_seq := coalesce(last_seq, 0) + 1;
    last_hash := coalesce(last_hash, sha256(convert_to('ratib-genesis', 'UTF8')));
    INSERT INTO audit_log (seq, at, actor_id, actor_name, actor_role, action, entity, entity_id, subject_employee, details, prev_hash, hash)
    VALUES (last_seq, new_at, p_actor, p_name, p_role, p_action, p_entity, coalesce(p_entity_id, ''), p_subject,
            coalesce(p_details, '{}'), last_hash,
            sha256(last_hash || audit_payload(last_seq, new_at, p_actor, p_name, p_role, p_action, p_entity,
                                              coalesce(p_entity_id, ''), p_subject, coalesce(p_details, '{}'))));
    RETURN last_seq;
END $$;

-- Walks the chain. Returns how many rows were checked and the first row that does not fit, if any.
CREATE FUNCTION audit_verify(OUT checked bigint, OUT broken_at bigint) LANGUAGE plpgsql AS $$
DECLARE
    r record;
    expected_prev bytea := sha256(convert_to('ratib-genesis', 'UTF8'));
BEGIN
    checked := 0;
    broken_at := NULL;
    FOR r IN SELECT * FROM audit_log ORDER BY seq LOOP
        checked := checked + 1;
        IF r.seq <> checked OR r.prev_hash <> expected_prev OR r.hash <> sha256(r.prev_hash || audit_payload(
               r.seq, r.at, r.actor_id, r.actor_name, r.actor_role, r.action, r.entity, r.entity_id,
               r.subject_employee, r.details)) THEN
            broken_at := r.seq;
            RETURN;
        END IF;
        expected_prev := r.hash;
    END LOOP;
END $$;

CREATE FUNCTION refuse(message text, code text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '%', message USING ERRCODE = code;
END $$;

CREATE FUNCTION audit_is_append_only() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM refuse('the audit log is append only', 'RT403');
    RETURN NULL;
END $$;
CREATE TRIGGER audit_log_append_only BEFORE UPDATE OR DELETE ON audit_log
    FOR EACH ROW EXECUTE FUNCTION audit_is_append_only();
CREATE TRIGGER audit_log_no_truncate BEFORE TRUNCATE ON audit_log
    FOR EACH STATEMENT EXECUTE FUNCTION audit_is_append_only();

-- A run moves forward one step at a time, and a locked run never changes again.
CREATE FUNCTION run_transition() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.status = 'locked' THEN
        PERFORM refuse('the run is locked', 'RT423');
    END IF;
    IF NEW.status <> OLD.status AND NOT (
        (OLD.status = 'draft' AND NEW.status = 'calculated') OR
        (OLD.status = 'calculated' AND NEW.status IN ('in_review')) OR
        (OLD.status = 'in_review' AND NEW.status IN ('approved', 'calculated')) OR
        (OLD.status = 'approved' AND NEW.status IN ('paid', 'calculated')) OR
        (OLD.status = 'paid' AND NEW.status = 'locked')
    ) THEN
        PERFORM refuse(format('a run cannot go from %s to %s', OLD.status, NEW.status), 'RT409');
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER payroll_runs_transition BEFORE UPDATE ON payroll_runs FOR EACH ROW EXECUTE FUNCTION run_transition();

CREATE FUNCTION run_is_open(p_run uuid) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    s text;
BEGIN
    SELECT status INTO s FROM payroll_runs WHERE id = p_run;
    IF s = 'locked' THEN
        PERFORM refuse('the run is locked', 'RT423');
    END IF;
    IF s IN ('approved', 'paid') THEN
        PERFORM refuse(format('the run is %s: its payslips cannot change', s), 'RT423');
    END IF;
END $$;

CREATE FUNCTION payslips_follow_run() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM run_is_open(CASE WHEN TG_OP = 'DELETE' THEN OLD.run_id ELSE NEW.run_id END);
    RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
END $$;
CREATE TRIGGER payslips_open BEFORE INSERT OR UPDATE OR DELETE ON payslips FOR EACH ROW EXECUTE FUNCTION payslips_follow_run();
CREATE TRIGGER run_issues_open BEFORE INSERT OR UPDATE OR DELETE ON run_issues FOR EACH ROW EXECUTE FUNCTION payslips_follow_run();

CREATE FUNCTION payslip_lines_follow_run() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM run_is_open((SELECT run_id FROM payslips WHERE id = CASE WHEN TG_OP = 'DELETE' THEN OLD.payslip_id ELSE NEW.payslip_id END));
    RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
END $$;
CREATE TRIGGER payslip_lines_open BEFORE INSERT OR UPDATE OR DELETE ON payslip_lines FOR EACH ROW EXECUTE FUNCTION payslip_lines_follow_run();

-- Salary files exist from approval on, and stay as they were once the run is locked.
CREATE FUNCTION wps_files_follow_run() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    s text;
BEGIN
    SELECT status INTO s FROM payroll_runs WHERE id = CASE WHEN TG_OP = 'DELETE' THEN OLD.run_id ELSE NEW.run_id END;
    IF s = 'locked' THEN
        PERFORM refuse('the run is locked', 'RT423');
    END IF;
    IF s NOT IN ('approved', 'paid') THEN
        PERFORM refuse(format('a salary file needs an approved run, this one is %s', s), 'RT409');
    END IF;
    RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
END $$;
CREATE TRIGGER wps_files_open BEFORE INSERT OR UPDATE OR DELETE ON wps_files FOR EACH ROW EXECUTE FUNCTION wps_files_follow_run();

CREATE FUNCTION rule_sets_are_versions() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM refuse('a rule set is never edited: add a new version', 'RT403');
    RETURN NULL;
END $$;
CREATE TRIGGER rule_sets_immutable BEFORE UPDATE OR DELETE ON rule_sets FOR EACH ROW EXECUTE FUNCTION rule_sets_are_versions();

CREATE FUNCTION contract_amounts_stay() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF (NEW.basic, NEW.housing, NEW.transport, NEW.other, NEW.effective_from, NEW.air_ticket_annual)
       IS DISTINCT FROM (OLD.basic, OLD.housing, OLD.transport, OLD.other, OLD.effective_from, OLD.air_ticket_annual) THEN
        PERFORM refuse('a contract version is never changed: add a new version', 'RT403');
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER contracts_versioned BEFORE UPDATE ON contracts FOR EACH ROW EXECUTE FUNCTION contract_amounts_stay();

-- The demo's story: which day it was written for, and whether it was written to the end. A demo database whose story no
-- longer reaches today, or whose seed stopped half-way, is made again (see `demo::ensure_fresh`).
CREATE TABLE demo_state (
    id smallint PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    story_day date NOT NULL,
    open_month date NOT NULL CHECK (extract(day FROM open_month) = 1),
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);
