//! Accounting core: a month of a small Thai service business, end to end.

use book_finance_core::accounting::{
    AccountDef, AccountType, AccountingError, ChartOfAccounts, Journal, PostingDate,
};
use book_finance_core::{
    AccountId, Currency, DomainError, LedgerEntry, Money, Posting, TransactionId,
};

fn thb(raw: &str) -> Money {
    Money::parse(Currency::Thb, raw).expect("valid THB")
}

fn date(raw: &str) -> PostingDate {
    PostingDate::parse(raw).expect("valid date")
}

fn entry(id: &str, debits: &[(&str, &str)], credits: &[(&str, &str)]) -> LedgerEntry {
    let mut postings = Vec::new();
    for (account, amount) in debits {
        postings.push(Posting::debit(AccountId::new(*account).unwrap(), thb(amount)).unwrap());
    }
    for (account, amount) in credits {
        postings.push(Posting::credit(AccountId::new(*account).unwrap(), thb(amount)).unwrap());
    }
    LedgerEntry::try_new(TransactionId::new(id).unwrap(), postings).expect("balanced")
}

/// Capital 50,000; invoice 10,700 incl. 7% VAT; client withholds 3% (300);
/// rent 5,000; software 1,070 incl. VAT; collection of the invoice.
fn january() -> Journal {
    let mut journal = Journal::new(ChartOfAccounts::thai_sme_default(), Currency::Thb);
    let posts = [
        (
            "2027-01-02",
            entry("capital", &[("1100", "50000.00")], &[("3000", "50000.00")]),
        ),
        (
            "2027-01-10",
            entry(
                "inv-001",
                &[("1200", "10700.00")],
                &[("4000", "10000.00"), ("2100", "700.00")],
            ),
        ),
        (
            "2027-01-15",
            entry("rent-jan", &[("5200", "5000.00")], &[("1100", "5000.00")]),
        ),
        (
            "2027-01-20",
            entry(
                "saas-jan",
                &[("5300", "1000.00"), ("1400", "70.00")],
                &[("1100", "1070.00")],
            ),
        ),
        (
            "2027-01-25",
            entry(
                "pay-001",
                &[("1100", "10400.00"), ("1300", "300.00")],
                &[("1200", "10700.00")],
            ),
        ),
    ];
    for (day, e) in posts {
        journal.post(date(day), e).expect("post");
    }
    journal
}

#[test]
fn trial_balance_balances_and_shows_each_side() {
    let tb = january().trial_balance(date("2027-01-31")).unwrap();
    assert!(tb.is_balanced());
    assert_eq!(tb.total_debit, thb("60700.00"));
    let bank = tb
        .lines
        .iter()
        .find(|l| l.account_id.as_str() == "1100")
        .unwrap();
    assert_eq!(bank.debit, thb("54330.00"));
    assert_eq!(bank.credit, thb("0.00"));
    let revenue = tb
        .lines
        .iter()
        .find(|l| l.account_id.as_str() == "4000")
        .unwrap();
    assert_eq!(revenue.credit, thb("10000.00"));
    assert!(tb.lines.iter().all(|l| l.account_id.as_str() != "1200")); // fully collected: no line
}

#[test]
fn income_statement_is_income_less_expenses_in_range() {
    let journal = january();
    let is = journal
        .income_statement(date("2027-01-01"), date("2027-01-31"))
        .unwrap();
    assert_eq!(is.total_income, thb("10000.00"));
    assert_eq!(is.total_expenses, thb("6000.00"));
    assert_eq!(is.net_income, thb("4000.00"));
    let mid = journal
        .income_statement(date("2027-01-01"), date("2027-01-12"))
        .unwrap();
    assert_eq!(mid.net_income, thb("10000.00"));
}

#[test]
fn balance_sheet_equation_holds() {
    let bs = january().balance_sheet(date("2027-01-31")).unwrap();
    assert!(bs.balances());
    assert_eq!(bs.total_assets, thb("54700.00")); // bank 54,330 + WHT 300 + input VAT 70
    assert_eq!(bs.total_liabilities, thb("700.00"));
    assert_eq!(bs.current_earnings, thb("4000.00"));
    assert_eq!(bs.total_equity, thb("54000.00"));
}

#[test]
fn close_moves_earnings_to_retained_and_locks_the_period() {
    let mut journal = january();
    let closing = journal
        .close_period(
            date("2027-01-31"),
            TransactionId::new("close-2027-01").unwrap(),
        )
        .unwrap()
        .expect("something to close");
    assert_eq!(closing.postings().len(), 4); // revenue, rent, software, retained earnings

    let bs = journal.balance_sheet(date("2027-01-31")).unwrap();
    assert!(bs.balances());
    assert_eq!(bs.current_earnings, thb("0.00"));
    let retained = bs
        .equity
        .iter()
        .find(|l| l.account_id.as_str() == "3100")
        .unwrap();
    assert_eq!(retained.amount, thb("4000.00"));

    // The income statement ignores the closing entry.
    let is = journal
        .income_statement(date("2027-01-01"), date("2027-01-31"))
        .unwrap();
    assert_eq!(is.net_income, thb("4000.00"));

    // No posting into the closed period; February is open.
    let late = entry("late-jan", &[("5900", "10.00")], &[("1000", "10.00")]);
    assert_eq!(
        journal.post(date("2027-01-31"), late.clone()),
        Err(AccountingError::PeriodClosed {
            date: date("2027-01-31"),
            closed_through: date("2027-01-31"),
        })
    );
    journal.post(date("2027-02-01"), late).unwrap();
    assert_eq!(
        journal.close_period(date("2027-01-31"), TransactionId::new("again").unwrap()),
        Err(AccountingError::CloseNotAfterPrevious {
            through: date("2027-01-31"),
            closed_through: date("2027-01-31"),
        })
    );
}

#[test]
fn a_loss_is_debited_to_retained_earnings() {
    let mut journal = Journal::new(ChartOfAccounts::thai_sme_default(), Currency::Thb);
    journal
        .post(
            date("2027-03-01"),
            entry("rent", &[("5200", "800.00")], &[("1000", "800.00")]),
        )
        .unwrap();
    journal
        .close_period(date("2027-03-31"), TransactionId::new("close").unwrap())
        .unwrap();
    let bs = journal.balance_sheet(date("2027-03-31")).unwrap();
    let retained = bs
        .equity
        .iter()
        .find(|l| l.account_id.as_str() == "3100")
        .unwrap();
    assert_eq!(retained.amount, thb("-800.00"));
    assert!(bs.balances());
}

#[test]
fn nothing_to_close_still_locks() {
    let mut journal = Journal::new(ChartOfAccounts::thai_sme_default(), Currency::Thb);
    let closed = journal
        .close_period(date("2027-01-31"), TransactionId::new("close").unwrap())
        .unwrap();
    assert!(closed.is_none());
    assert_eq!(journal.closed_through(), Some(date("2027-01-31")));
}

#[test]
fn posts_are_checked_against_the_chart_currency_and_ids() {
    let mut journal = january();
    assert_eq!(
        journal.post(
            date("2027-02-01"),
            entry("x", &[("9999", "1.00")], &[("1000", "1.00")])
        ),
        Err(AccountingError::UnknownAccount(
            AccountId::new("9999").unwrap()
        ))
    );
    assert!(matches!(
        journal.post(
            date("2027-02-01"),
            entry("capital", &[("1000", "1.00")], &[("3000", "1.00")])
        ),
        Err(AccountingError::Domain(DomainError::DuplicateTransaction(
            _
        )))
    ));
    let usd = LedgerEntry::try_new(
        TransactionId::new("usd").unwrap(),
        [
            Posting::debit(
                AccountId::new("1000").unwrap(),
                Money::parse(Currency::Usd, "1.00").unwrap(),
            )
            .unwrap(),
            Posting::credit(
                AccountId::new("3000").unwrap(),
                Money::parse(Currency::Usd, "1.00").unwrap(),
            )
            .unwrap(),
        ],
    )
    .unwrap();
    assert!(matches!(
        journal.post(date("2027-02-01"), usd),
        Err(AccountingError::Domain(
            DomainError::CurrencyMismatch { .. }
        ))
    ));
}

#[test]
fn chart_rules() {
    let cash = AccountDef::new("1000", "Cash", AccountType::Asset).unwrap();
    assert_eq!(
        ChartOfAccounts::new([cash.clone(), cash.clone()], "1000"),
        Err(AccountingError::DuplicateAccount(
            AccountId::new("1000").unwrap()
        ))
    );
    assert_eq!(
        ChartOfAccounts::new([cash], "1000"),
        Err(AccountingError::RetainedEarningsNotEquity(
            AccountId::new("1000").unwrap()
        ))
    );
    assert!(AccountDef::new("1", " ", AccountType::Asset).is_err());
    assert_eq!(
        AccountType::Income.normal_balance(),
        book_finance_core::Direction::Credit
    );
    assert!(AccountType::Expense.is_temporary() && !AccountType::Equity.is_temporary());
}

#[test]
fn dates_are_real_calendar_days() {
    assert!(PostingDate::parse("2028-02-29").is_ok());
    for bad in [
        "2027-02-29",
        "2027-13-01",
        "2027-00-10",
        "2027-1-01",
        "27-01-01",
        "2027-01-32",
        "2027/01/01",
    ] {
        assert_eq!(
            PostingDate::parse(bad),
            Err(AccountingError::InvalidDate),
            "{bad}"
        );
    }
    assert_eq!(date("2027-01-05").to_string(), "2027-01-05");
    assert!(date("2027-01-05") < date("2027-02-01"));
    assert_eq!(
        january().income_statement(date("2027-02-01"), date("2027-01-01")),
        Err(AccountingError::InvalidRange)
    );
}

#[test]
fn journal_volume_stays_in_range_so_reports_cannot_overflow() {
    let mut journal = Journal::new(ChartOfAccounts::thai_sme_default(), Currency::Thb);
    let half = i128::MAX / 2;
    let big = |id: &str| {
        LedgerEntry::try_new(
            TransactionId::new(id).unwrap(),
            [
                Posting::debit(
                    AccountId::new("1000").unwrap(),
                    Money::new(Currency::Thb, half),
                )
                .unwrap(),
                Posting::credit(
                    AccountId::new("3000").unwrap(),
                    Money::new(Currency::Thb, half),
                )
                .unwrap(),
            ],
        )
        .unwrap()
    };
    journal.post(date("2027-01-01"), big("a")).unwrap();
    assert_eq!(
        journal.post(date("2027-01-02"), big("b")),
        Err(AccountingError::Domain(DomainError::InvalidAmount))
    );
    assert!(
        journal
            .balance_sheet(date("2027-01-31"))
            .unwrap()
            .balances()
    );
    assert!(
        journal
            .trial_balance(date("2027-01-31"))
            .unwrap()
            .is_balanced()
    );
}

#[test]
fn years_have_four_digits() {
    assert_eq!(
        PostingDate::new(10000, 1, 1),
        Err(AccountingError::InvalidDate)
    );
    assert_eq!(
        PostingDate::new(9999, 12, 31).unwrap().to_string(),
        "9999-12-31"
    );
}
