-- A calculation replaces the payslips that changed. A PDF that was made of the old draft stays, without its payslip:
-- before, it stopped every further calculation of the run.
ALTER TABLE documents DROP CONSTRAINT documents_payslip_id_fkey;
ALTER TABLE documents ADD CONSTRAINT documents_payslip_id_fkey FOREIGN KEY (payslip_id) REFERENCES payslips ON DELETE SET NULL;
