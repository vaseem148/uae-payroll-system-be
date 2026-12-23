"""A second payroll calculator, written from the text of the law and not from the engine.

It works day by day and shares no code with `ratib-engine`. It writes `cases.json`: for each case the input of the
engine and the lines that the law gives. `by_hand.rs` compares the two to the fils. Run it with
`python engine/tests/by_hand/calculator.py`; it needs only the standard library.

Where the law leaves the choice to the company, it does what the README says: a part of a month is paid by its calendar
days, each contract version of a month is an amount of its own, a wage of a day or an hour and the days of a gratuity
keep four decimals, and an instalment of a loan takes at most 20% of the wage.

FDL = Federal Decree-Law No. 33 of 2021, CR = Cabinet Resolution No. 1 of 2022.
"""

import json
from datetime import date, timedelta
from fractions import Fraction as F
from pathlib import Path

DAY = timedelta(days=1)


def rounded(x, places):
    """Halves away from zero."""
    sign, one = (-1 if x < 0 else 1), 10**places
    return sign * F(int(abs(x) * one + F(1, 2)), one)


def fils(x):
    return rounded(x, 2)


def rate(x):
    return rounded(x, 4)


def text(x):
    cents = fils(x) * 100
    assert cents.denominator == 1
    n = int(cents)
    return f"{'-' if n < 0 else ''}{abs(n) // 100}.{abs(n) % 100:02d}"


def d(s):
    return date.fromisoformat(s)


def span(a, b):
    while a <= b:
        yield a
        a += DAY


def month_of(period):
    y, m = map(int, period.split("-"))
    first = date(y, m, 1)
    last = (date(y + (m == 12), m % 12 + 1, 1)) - DAY
    return first, last


def anniversary(join, on):
    """The first day of the year of service that `on` lies in; 29 February starts again on 1 March or 28 February."""
    y = on.year
    while True:
        try:
            start = date(y, join.month, join.day)
        except ValueError:
            start = date(y, 2, 28)
        if start <= on:
            return max(start, join)
        y -= 1


class Case:
    def __init__(self, name, period, join, contracts, last=None, why=""):
        self.name, self.period, self.why = name, period, why
        self.join, self.last = d(join), d(last) if last else None
        # (from, basic, housing, transport, other)
        self.contracts = [(d(c[0]), *map(F, c[1:])) for c in contracts]
        self.time, self.leave, self.holidays, self.items, self.advances = [], [], [], [], []
        self.probation_end = None
        self.sick_before = self.maternity_before = 0
        self.pension = self.january = None
        self.unpaid_service, self.leave_left = 0, None

    def contract(self, day):
        return [c for c in self.contracts if c[0] <= day][-1]

    # ---- the law ----

    def lines(self):
        first, last = month_of(self.period)
        in_month = (last - first).days + 1
        start, end = max(first, self.join), min(last, self.last or last)
        days = list(span(start, end))
        out = {}

        def add(code, amount):
            if fils(amount):
                out[code] = out.get(code, F(0)) + fils(amount)

        # Fixed pay: the monthly amount, for a part of the month by calendar days (company policy; Art. 67 is silent).
        for i, code in enumerate(["basic", "housing", "transport", "other_allowance"], 1):
            for c in self.contracts:
                add(code, sum(self.contract(x)[i] for x in days if self.contract(x) == c) / F(in_month))

        def wage(x):
            return rate(sum(self.contract(x)[1:5]) / in_month)

        # Days without pay, or with half pay. A day is one thing only: approved leave comes before absence.
        kind_of = {}
        for kind, a, b in self.leave:
            for x in span(max(a, start), min(b, end)):
                kind_of[x] = kind
        sick, year = self.sick_before, anniversary(self.join, first)
        maternity = self.maternity_before
        lost = {}
        for x in days:
            kind = kind_of.get(x)
            if anniversary(self.join, x) != year:
                year, sick = anniversary(self.join, x), 0
            if kind == "sick":
                if self.probation_end and x <= self.probation_end:
                    lost["sick_unpaid"] = lost.get("sick_unpaid", 0) + wage(x)  # FDL 31(2): not paid in probation
                    continue
                sick += 1  # FDL 31(3): 15 days full, 30 half, 45 without
                if sick > 45:
                    lost["sick_unpaid"] = lost.get("sick_unpaid", 0) + wage(x)
                elif sick > 15:
                    lost["sick_half_pay"] = lost.get("sick_half_pay", 0) + wage(x) / 2
            elif kind == "maternity":
                maternity += 1  # FDL 30(1): 45 days full, 15 half
                if maternity > 60:
                    lost["maternity_unpaid"] = lost.get("maternity_unpaid", 0) + wage(x)
                elif maternity > 45:
                    lost["maternity_half_pay"] = lost.get("maternity_half_pay", 0) + wage(x) / 2
            elif kind == "unpaid":
                lost["unpaid_leave"] = lost.get("unpaid_leave", 0) + wage(x)
            elif kind is None and any(t[0] == x and t[1] == "unpaid_absence" for t in self.time):
                lost["unpaid_absence"] = lost.get("unpaid_absence", 0) + wage(x)
        for code, amount in lost.items():
            add(code, -F(amount))

        # Hours: a month has 30 days (FDL 67) and a day 8 hours (FDL 17). FDL 19(2), (3): 25% and 50% on the basic wage.
        # FDL 19(4), 28(2): on a day off the wage of the day, and 50% of the basic wage on top.
        hours = {}
        for x, kind, h in self.time:
            c, h = self.contract(x), F(h)
            hour, whole = rate(c[1] / 240), rate(sum(c[1:5]) / 240)
            code, amount = {
                "overtime": ("overtime", h * hour * F(5, 4)),
                "night_overtime": ("overtime_night", h * hour * F(3, 2)),
                "rest_day": ("rest_day_work", h * (whole + hour / 2)),
                "public_holiday": ("public_holiday_work", h * (whole + hour / 2)),
                "unpaid_absence": (None, F(0)),
            }[kind]
            if code:
                hours[code] = hours.get(code, F(0)) + amount
        for code, amount in hours.items():
            add(code, amount)

        for category, amount in self.items:
            if category in ("bonus", "commission", "allowance", "reimbursement", "other_earning"):
                add(category, F(amount))
        earned = sum(v for k, v in out.items() if k != "reimbursement")

        # The final settlement: FDL 51 and 67 (21 and 30 days of the basic wage a year, a year has 365 days, at most two
        # years' wage), unpaid days are not service; unused leave on the basic wage (CR 19).
        settlement = F(0)
        if self.last and first <= self.last <= last:
            basic = self.contract(self.last)[1]
            served = (self.last - self.join).days + 1 - self.unpaid_service
            if served >= 365 and not self.pension:
                years = F(served, 365)
                owed = min(years, F(5)) * 21 + max(years - 5, F(0)) * 30
                add("gratuity", min(rate(owed) * rate(basic / 30), basic * 24))
            add("leave_encashment", F(self.leave_left or 0) * rate(basic / 30))
            settlement = out.get("gratuity", F(0)) + out.get("leave_encashment", F(0))

        # Deductions. FDL 25(1): advances and overpayments 20%, fines 5%, court debts 25%, damage 5 days' wage; FDL 25(2):
        # 50% of the wage together. From a final settlement debts are taken in full, as far as it goes (FDL 51(7)).
        cut = {}
        if self.pension:
            scheme = {
                "gpssa_2023": (F(11, 100), F(15, 100), 3000, 70000),
                "gpssa_1999": (F(5, 100), F(125, 1000), 1000, 50000),
                "adpf_2023": (F(11, 100), F(15, 100), 6000, 100000),
            }[self.pension]
            salary = min(max(F(self.january), scheme[2]), scheme[3])
            cut["pension_employee"] = fils(salary * scheme[0])
            employer = scheme[1]
            if self.pension == "gpssa_2023" and salary < 20000:
                employer -= F(25, 1000)  # Law 57 of 2023: below 20,000 the government pays 2.5 of the 15 points
            out["pension_employer"] = fils(salary * employer)
        room = fils(earned / 2) - sum(cut.values())
        gross_day = sum(self.contract(end)[1:5]) / 30
        caps = {
            "court_debt": fils(earned / 4),
            # There is no next instalment for a leaver: of the wage, the 50% of the law is the limit.
            "loan": room if self.last else fils(earned / 5),
            "overpayment": fils(earned / 5),
            "damage": fils(gross_day * 5),
            "fine": fils(earned / 20),
            "other_deduction": fils(earned / 2),
        }
        due = [("advance", "loan", min(F(i), F(o)), F(o)) for o, i in self.advances]
        due += [(c, "loan" if c in ("loan", "advance") else c, F(a), F(a)) for c, a in self.items if c in caps or c == "loan"]
        order = ["court_debt", "loan", "overpayment", "damage", "fine", "other_deduction"]
        for code, cap, now, all_of_it in sorted(due, key=lambda x: order.index(x[1])):
            take = min(now, caps[cap], room)
            caps[cap] -= take
            room -= take
            if self.last and cap != "other_deduction":
                more = min(all_of_it - take, settlement)
                take += more
                settlement -= more
            cut[code] = cut.get(code, F(0)) + take
        out.update({k: v for k, v in cut.items() if v})
        earning = sum(v for k, v in out.items() if k not in cut and k != "pension_employer")
        out["net"] = earning - sum(cut.values())
        return out

    # ---- the same facts as the engine reads them ----

    def engine_input(self):
        contracts = []
        for i, c in enumerate(self.contracts):
            later = self.contracts[i + 1][0] - DAY if i + 1 < len(self.contracts) else None
            contracts.append({
                "effective_from": str(c[0]), "effective_to": later and str(later),
                "basic": text(c[1]), "housing": text(c[2]), "transport": text(c[3]), "other": text(c[4]),
                "rest_days": [6], "air_ticket_annual": "0",
            })
        name = {"en": "x", "ar": "x"}
        exit = None
        if self.last:
            exit = {"leave_balance_days": str(self.leave_left or 0), "service_unpaid_days": self.unpaid_service}
        return {
            "period": self.period, "join_date": str(self.join), "last_day": self.last and str(self.last),
            "probation_end": self.probation_end and str(self.probation_end),
            "uae_national": self.pension is not None, "pension_scheme": self.pension,
            "pension_salary": None if self.january is None else text(F(self.january)),
            "contracts": contracts,
            "time": [{"date": str(x), "kind": k, "hours": h} for x, k, h in self.time],
            "leave": [{"kind": k, "from": str(a), "to": str(b)} for k, a, b in self.leave],
            "sick_days_before": self.sick_before, "maternity_days_before": self.maternity_before,
            "holidays": [{"date": str(x), "name": name} for x in self.holidays],
            "items": [{"id": f"item-{i}", "category": c, "label": name, "amount": a} for i, (c, a) in enumerate(self.items)],
            "advances": [{"id": f"advance-{i}", "label": name, "outstanding": o, "instalment": n}
                         for i, (o, n) in enumerate(self.advances)],
            "exit": exit,
        }


def t(day, kind, hours="0"):
    return (d(day), kind, hours)


def cases():
    # 1
    yield Case("a joiner in the middle of a month", "2026-11", "2026-11-17", [("2026-11-17", 3300, 1450, 250, 75)])
    # 2
    c = Case("a joiner on 29 February", "2028-02", "2028-02-29", [("2028-02-29", 7000, 2000, 500, 0)])
    yield c
    # 3
    yield Case("a raise in the middle of a month", "2026-10", "2021-03-01",
               [("2021-03-01", 6100, 2400, 700, 0), ("2026-10-13", 6850, 2650, 700, 150)])
    # 4
    c = Case("overtime by day and by night at an odd rate", "2026-09", "2022-05-10", [("2022-05-10", 3170, 1100, 430, 0)])
    c.time = [t("2026-09-02", "overtime", "1.75"), t("2026-09-08", "overtime", "2"), t("2026-09-15", "overtime", "1.25"),
              t("2026-09-16", "night_overtime", "1.5"), t("2026-09-23", "night_overtime", "2")]
    yield c
    # 5
    c = Case("work on a rest day and on National Day", "2026-12", "2023-01-08", [("2023-01-08", 2890, 1210, 300, 100)])
    c.holidays = [d("2026-12-02"), d("2026-12-03")]
    c.time = [t("2026-12-02", "public_holiday", "8"), t("2026-12-03", "public_holiday", "5.5"), t("2026-12-13", "rest_day", "7")]
    yield c
    # 6
    c = Case("sick from full pay into half pay", "2026-08", "2024-02-12", [("2024-02-12", 4300, 1700, 400, 0)])
    c.sick_before = 9
    c.leave = [("sick", d("2026-08-10"), d("2026-08-27"))]
    yield c
    # 7
    c = Case("sick over the end of the month and out of the half-pay days", "2026-07", "2020-09-01", [("2020-09-01", 5200, 1900, 600, 0)])
    c.sick_before = 38
    c.leave = [("sick", d("2026-06-20"), d("2026-07-16"))]
    yield c
    # 8
    c = Case("sick over the anniversary: the count starts again", "2026-05", "2019-05-15", [("2019-05-15", 5200, 1900, 600, 0)])
    c.sick_before = 44
    c.leave = [("sick", d("2026-05-12"), d("2026-05-18"))]
    yield c
    # 9
    c = Case("sick over the end of probation", "2026-06", "2026-01-01", [("2026-01-01", 3600, 1400, 350, 0)])
    c.probation_end = d("2026-06-30")
    c.leave = [("sick", d("2026-06-24"), d("2026-07-02"))]
    yield c
    # 10
    c = Case("absent on a day of leave, and absent on others", "2027-02", "2022-02-01", [("2022-02-01", 2700, 900, 300, 0)])
    c.leave = [("annual", d("2027-02-08"), d("2027-02-12"))]
    c.time = [t("2027-02-10", "unpaid_absence"), t("2027-02-15", "unpaid_absence"), t("2027-02-28", "unpaid_absence")]
    yield c
    # 11
    c = Case("unpaid leave in from the month before", "2027-02", "2022-02-01", [("2022-02-01", 9100, 3300, 800, 40)])
    c.leave = [("unpaid", d("2027-01-20"), d("2027-02-11"))]
    yield c
    # 12
    c = Case("a maternity leave over all three bands", "2026-04", "2021-08-08", [("2021-08-08", 8200, 3000, 900, 0)])
    c.maternity_before = 40
    c.leave = [("maternity", d("2026-02-20"), d("2026-04-28"))]
    yield c
    # 13
    c = Case("an advance, a fine and a court debt under their caps", "2026-03", "2021-08-08", [("2021-08-08", 4150, 1350, 330, 0)])
    c.advances = [("7000", "2500")]
    c.items = [("fine", "900"), ("court_debt", "1900"), ("bonus", "615.55")]
    yield c
    # 14
    c = Case("damage of more than five days' wage, and expenses", "2026-03", "2021-08-08", [("2021-08-08", 4150, 1350, 330, 0)])
    c.items = [("damage", "2600"), ("reimbursement", "812.40"), ("other_deduction", "75.25")]
    yield c
    # 15
    c = Case("a national of the new pension law under 20,000, with a raise since January", "2026-10", "2024-03-01",
             [("2024-03-01", 9000, 4000, 1000, 0), ("2026-04-01", 14000, 5000, 1500, 0)])
    c.pension, c.january = "gpssa_2023", 14000
    yield c
    # 16
    c = Case("a national of the old pension law above its limit", "2026-10", "2012-03-01", [("2012-03-01", 41000, 15000, 3500, 0)])
    c.pension, c.january = "gpssa_1999", 59500
    yield c
    # 17
    c = Case("a national of the Abu Dhabi fund with an advance", "2026-12", "2024-06-01", [("2024-06-01", 17250, 6400, 1100, 0)])
    c.pension, c.january = "adpf_2023", 24750
    c.advances = [("30000", "6000")]
    yield c
    # 18
    c = Case("a month without a paid day", "2026-11", "2022-02-01", [("2022-02-01", 2700, 900, 300, 0)])
    c.leave = [("unpaid", d("2026-10-20"), d("2026-12-05"))]
    c.advances = [("1000", "500")]
    yield c

    # Settlements.
    # 19
    c = Case("leaves a day before the first year is full", "2026-11", "2025-11-10", [("2025-11-10", 6000, 2000, 500, 0)], "2026-11-08")
    c.leave_left = "11.5"
    yield c
    # 20
    c = Case("leaves after a year to the day", "2026-11", "2025-11-10", [("2025-11-10", 6000, 2000, 500, 0)], "2026-11-09")
    c.leave_left = "4.25"
    yield c
    # 21
    c = Case("leaves after more than five years, with unpaid days", "2026-12", "2018-04-23", [("2018-04-23", 7350, 2800, 900, 120)], "2026-12-18")
    c.unpaid_service, c.leave_left = 47, "18.75"
    yield c
    # 22
    c = Case("leaves after a very long service: the cap of two years' wage", "2026-06", "1996-02-01", [("1996-02-01", 11000, 4000, 1000, 0)],
             "2026-06-30")
    c.leave_left = "30"
    yield c
    # 23
    c = Case("leaves with an advance, a loan and damage still owed", "2026-09", "2023-07-16", [("2023-07-16", 3800, 1500, 400, 0)], "2026-09-09")
    c.leave_left = "6.5"
    c.advances = [("5200", "650")]
    c.items = [("damage", "1450"), ("loan", "3100")]
    yield c
    # 24
    c = Case("leaves owing more than the settlement", "2026-09", "2025-07-16", [("2025-07-16", 2400, 800, 300, 0)], "2026-09-03")
    c.leave_left = "1.5"
    c.advances = [("9000", "900")]
    yield c
    # 25
    c = Case("leaves on the last day of February after a raise", "2027-02", "2016-02-29",
             [("2016-02-29", 5000, 1800, 450, 0), ("2027-02-15", 5600, 2000, 450, 0)], "2027-02-28")
    c.unpaid_service, c.leave_left = 12, "22.1"
    yield c


def main():
    out = []
    for c in cases():
        out.append({"name": c.name, "input": c.engine_input(), "expected": {k: text(v) for k, v in c.lines().items()}})
    path = Path(__file__).with_name("cases.json")
    path.write_text(json.dumps(out, indent=1) + "\n", encoding="utf-8", newline="\n")
    print(f"{len(out)} cases")


main()
