//! Accounting core on top of the ledger kernel: chart of accounts, a dated
//! journal, trial balance, income statement, balance sheet and period close.
//!
//! Pure like the rest of the crate: no I/O, no clock, no environment. Money is
//! integer minor units in one currency per journal; every entry is a balanced
//! [`LedgerEntry`], so the trial balance always balances and the balance sheet
//! equation (assets = liabilities + equity + current earnings) holds by
//! construction. Errors are [`AccountingError`], kept apart from
//! [`DomainError`] so the kernel's pinned public API does not change.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use crate::{AccountId, Currency, Direction, DomainError, LedgerEntry, Money, TransactionId};

/// The five account types of double-entry bookkeeping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AccountType {
    Asset,
    Liability,
    Equity,
    Income,
    Expense,
}

impl AccountType {
    /// The side on which a balance of this type is normally carried.
    pub const fn normal_balance(self) -> Direction {
        match self {
            Self::Asset | Self::Expense => Direction::Debit,
            Self::Liability | Self::Equity | Self::Income => Direction::Credit,
        }
    }

    /// Income and expense accounts are closed into retained earnings.
    pub const fn is_temporary(self) -> bool {
        matches!(self, Self::Income | Self::Expense)
    }
}

/// One account in the chart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountDef {
    id: AccountId,
    name: String,
    kind: AccountType,
}

impl AccountDef {
    pub fn new(id: &str, name: &str, kind: AccountType) -> Result<Self, AccountingError> {
        let id = AccountId::new(id)?;
        let name = name.trim();
        if name.is_empty() {
            return Err(AccountingError::EmptyAccountName(id));
        }
        Ok(Self {
            id,
            name: name.to_owned(),
            kind,
        })
    }

    pub fn id(&self) -> &AccountId {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn kind(&self) -> AccountType {
        self.kind
    }
}

/// A chart of accounts with one retained-earnings (equity) account that
/// period closes post into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChartOfAccounts {
    accounts: BTreeMap<AccountId, AccountDef>,
    retained_earnings: AccountId,
}

impl ChartOfAccounts {
    pub fn new(
        accounts: impl IntoIterator<Item = AccountDef>,
        retained_earnings: &str,
    ) -> Result<Self, AccountingError> {
        let mut map = BTreeMap::new();
        for account in accounts {
            let id = account.id().clone();
            if map.insert(id.clone(), account).is_some() {
                return Err(AccountingError::DuplicateAccount(id));
            }
        }
        let retained_earnings = AccountId::new(retained_earnings)?;
        match map.get(&retained_earnings) {
            Some(def) if def.kind() == AccountType::Equity => {}
            Some(_) => {
                return Err(AccountingError::RetainedEarningsNotEquity(
                    retained_earnings,
                ));
            }
            None => return Err(AccountingError::UnknownAccount(retained_earnings)),
        }
        Ok(Self {
            accounts: map,
            retained_earnings,
        })
    }

    /// A small chart for a Thai sole proprietor or SME selling services.
    /// Codes follow the usual 1-5 grouping; rename or extend as needed.
    pub fn thai_sme_default() -> Self {
        use AccountType::{Asset, Equity, Expense, Income, Liability};
        let rows: [(&str, &str, AccountType); 22] = [
            ("1000", "Cash", Asset),
            ("1100", "Bank", Asset),
            ("1200", "Accounts receivable", Asset),
            ("1300", "Withholding tax receivable", Asset),
            ("1400", "Input VAT", Asset),
            ("1500", "Equipment", Asset),
            ("1590", "Accumulated depreciation", Asset),
            ("2000", "Accounts payable", Liability),
            ("2100", "Output VAT", Liability),
            ("2200", "Withholding tax payable", Liability),
            ("2300", "Loans payable", Liability),
            ("3000", "Owner's capital", Equity),
            ("3100", "Retained earnings", Equity),
            ("3200", "Owner's drawings", Equity),
            ("4000", "Service revenue", Income),
            ("4100", "Other income", Income),
            ("5000", "Cost of services", Expense),
            ("5100", "Salaries and wages", Expense),
            ("5200", "Rent", Expense),
            ("5300", "Software and subscriptions", Expense),
            ("5400", "Fees and commissions", Expense),
            ("5900", "Other expenses", Expense),
        ];
        let defs = rows
            .iter()
            .map(|(id, name, kind)| AccountDef::new(id, name, *kind).expect("static chart"));
        Self::new(defs, "3100").expect("static chart is valid")
    }

    pub fn get(&self, id: &AccountId) -> Option<&AccountDef> {
        self.accounts.get(id)
    }

    pub fn accounts(&self) -> impl Iterator<Item = &AccountDef> {
        self.accounts.values()
    }

    pub fn retained_earnings(&self) -> &AccountId {
        &self.retained_earnings
    }
}

/// A calendar date (proleptic Gregorian), validated, ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PostingDate {
    year: u16,
    month: u8,
    day: u8,
}

impl PostingDate {
    pub fn new(year: u16, month: u8, day: u8) -> Result<Self, AccountingError> {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => 0,
        };
        if year == 0 || year > 9999 || day == 0 || day > days {
            return Err(AccountingError::InvalidDate);
        }
        Ok(Self { year, month, day })
    }

    /// Parses `YYYY-MM-DD` exactly.
    pub fn parse(raw: &str) -> Result<Self, AccountingError> {
        let bytes = raw.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return Err(AccountingError::InvalidDate);
        }
        let digits = |range: std::ops::Range<usize>| -> Result<u16, AccountingError> {
            let part = &raw[range];
            if !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(AccountingError::InvalidDate);
            }
            part.parse().map_err(|_| AccountingError::InvalidDate)
        };
        let month = u8::try_from(digits(5..7)?).map_err(|_| AccountingError::InvalidDate)?;
        let day = u8::try_from(digits(8..10)?).map_err(|_| AccountingError::InvalidDate)?;
        Self::new(digits(0..4)?, month, day)
    }
}

impl fmt::Display for PostingDate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:04}-{:02}-{:02}",
            self.year, self.month, self.day
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountingError {
    Domain(DomainError),
    EmptyAccountName(AccountId),
    DuplicateAccount(AccountId),
    UnknownAccount(AccountId),
    RetainedEarningsNotEquity(AccountId),
    InvalidDate,
    /// The entry is dated on or before the last closed date.
    PeriodClosed {
        date: PostingDate,
        closed_through: PostingDate,
    },
    /// A close must come after the previous close.
    CloseNotAfterPrevious {
        through: PostingDate,
        closed_through: PostingDate,
    },
    /// A report range whose start is after its end.
    InvalidRange,
}

impl fmt::Display for AccountingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Domain(error) => write!(formatter, "{error}"),
            Self::EmptyAccountName(id) => write!(formatter, "account {} has no name", id.as_str()),
            Self::DuplicateAccount(id) => {
                write!(formatter, "account {} is defined twice", id.as_str())
            }
            Self::UnknownAccount(id) => {
                write!(formatter, "account {} is not in the chart", id.as_str())
            }
            Self::RetainedEarningsNotEquity(id) => {
                write!(
                    formatter,
                    "retained earnings account {} is not equity",
                    id.as_str()
                )
            }
            Self::InvalidDate => write!(formatter, "date must be a real YYYY-MM-DD"),
            Self::PeriodClosed {
                date,
                closed_through,
            } => write!(
                formatter,
                "{date} is in a closed period (closed through {closed_through})"
            ),
            Self::CloseNotAfterPrevious {
                through,
                closed_through,
            } => write!(
                formatter,
                "close through {through} is not after the last close ({closed_through})"
            ),
            Self::InvalidRange => write!(formatter, "report range starts after it ends"),
        }
    }
}

impl std::error::Error for AccountingError {}

impl From<DomainError> for AccountingError {
    fn from(error: DomainError) -> Self {
        Self::Domain(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct JournalRecord {
    date: PostingDate,
    entry: LedgerEntry,
    closing: bool,
}

/// One line of a report: an account and its balance on its normal side
/// (negative when the account carries a balance on the other side).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportLine {
    pub account_id: AccountId,
    pub name: String,
    pub kind: AccountType,
    pub amount: Money,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialBalanceLine {
    pub account_id: AccountId,
    pub name: String,
    pub kind: AccountType,
    pub debit: Money,
    pub credit: Money,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialBalance {
    pub as_of: PostingDate,
    pub lines: Vec<TrialBalanceLine>,
    pub total_debit: Money,
    pub total_credit: Money,
}

impl TrialBalance {
    pub fn is_balanced(&self) -> bool {
        self.total_debit == self.total_credit
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomeStatement {
    pub from: PostingDate,
    pub to: PostingDate,
    pub income: Vec<ReportLine>,
    pub expenses: Vec<ReportLine>,
    pub total_income: Money,
    pub total_expenses: Money,
    pub net_income: Money,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceSheet {
    pub as_of: PostingDate,
    pub assets: Vec<ReportLine>,
    pub liabilities: Vec<ReportLine>,
    pub equity: Vec<ReportLine>,
    /// Income less expenses not yet closed into retained earnings.
    pub current_earnings: Money,
    pub total_assets: Money,
    pub total_liabilities: Money,
    /// Equity accounts plus current earnings.
    pub total_equity: Money,
}

impl BalanceSheet {
    /// Assets = liabilities + equity (including current earnings).
    pub fn balances(&self) -> bool {
        self.total_liabilities.checked_add(self.total_equity) == Ok(self.total_assets)
    }
}

/// A dated, single-currency journal checked against a chart of accounts.
#[derive(Debug, Clone)]
pub struct Journal {
    chart: ChartOfAccounts,
    currency: Currency,
    records: Vec<JournalRecord>,
    transaction_ids: HashSet<TransactionId>,
    closed_through: Option<PostingDate>,
    /// Sum of every posting's amount (debits and credits). Kept within
    /// `i128`, it bounds every partial sum a report or a close computes, so
    /// those can never overflow whatever the posting order.
    volume: i128,
}

impl Journal {
    pub fn new(chart: ChartOfAccounts, currency: Currency) -> Self {
        Self {
            chart,
            currency,
            records: Vec::new(),
            transaction_ids: HashSet::new(),
            closed_through: None,
            volume: 0,
        }
    }

    pub fn chart(&self) -> &ChartOfAccounts {
        &self.chart
    }

    pub const fn currency(&self) -> Currency {
        self.currency
    }

    pub const fn closed_through(&self) -> Option<PostingDate> {
        self.closed_through
    }

    /// Posts a balanced entry dated `date`. Every account must be in the
    /// chart, the currency must be the journal's, the transaction id new and
    /// the date after the last close.
    pub fn post(&mut self, date: PostingDate, entry: LedgerEntry) -> Result<(), AccountingError> {
        self.check_open(date)?;
        self.validate(&entry)?;
        let volume = self.volume_after(&entry)?;
        self.push(date, entry, false, volume)
    }

    fn volume_after(&self, entry: &LedgerEntry) -> Result<i128, AccountingError> {
        let mut volume = self.volume;
        for posting in entry.postings() {
            volume = volume
                .checked_add(posting.amount().minor_units())
                .ok_or(DomainError::InvalidAmount)?;
        }
        Ok(volume)
    }

    fn check_open(&self, date: PostingDate) -> Result<(), AccountingError> {
        match self.closed_through {
            Some(closed_through) if date <= closed_through => Err(AccountingError::PeriodClosed {
                date,
                closed_through,
            }),
            _ => Ok(()),
        }
    }

    fn validate(&self, entry: &LedgerEntry) -> Result<(), AccountingError> {
        for posting in entry.postings() {
            if self.chart.get(posting.account_id()).is_none() {
                return Err(AccountingError::UnknownAccount(
                    posting.account_id().clone(),
                ));
            }
            if posting.amount().currency() != self.currency {
                return Err(DomainError::CurrencyMismatch {
                    expected: self.currency,
                    actual: posting.amount().currency(),
                }
                .into());
            }
        }
        if self.transaction_ids.contains(entry.transaction_id()) {
            return Err(DomainError::DuplicateTransaction(entry.transaction_id().clone()).into());
        }
        Ok(())
    }

    fn push(
        &mut self,
        date: PostingDate,
        entry: LedgerEntry,
        closing: bool,
        volume: i128,
    ) -> Result<(), AccountingError> {
        self.volume = volume;
        self.transaction_ids.insert(entry.transaction_id().clone());
        self.records.push(JournalRecord {
            date,
            entry,
            closing,
        });
        Ok(())
    }

    /// Signed (debit positive) balance per account over the records `keep`.
    fn balances(
        &self,
        keep: impl Fn(&JournalRecord) -> bool,
    ) -> Result<BTreeMap<AccountId, i128>, AccountingError> {
        let mut out: BTreeMap<AccountId, i128> = BTreeMap::new();
        for record in self.records.iter().filter(|r| keep(r)) {
            for posting in record.entry.postings() {
                let minor = posting.amount().minor_units();
                let signed = match posting.direction() {
                    Direction::Debit => minor,
                    Direction::Credit => minor.checked_neg().ok_or(DomainError::InvalidAmount)?,
                };
                let slot = out.entry(posting.account_id().clone()).or_insert(0);
                *slot = slot.checked_add(signed).ok_or(DomainError::InvalidAmount)?;
            }
        }
        Ok(out)
    }

    fn money(&self, minor: i128) -> Money {
        Money::new(self.currency, minor)
    }

    fn normal(kind: AccountType, signed: i128) -> Result<i128, AccountingError> {
        match kind.normal_balance() {
            Direction::Debit => Ok(signed),
            Direction::Credit => Ok(signed.checked_neg().ok_or(DomainError::InvalidAmount)?),
        }
    }

    fn lines(
        &self,
        balances: &BTreeMap<AccountId, i128>,
        kind: AccountType,
    ) -> Result<(Vec<ReportLine>, i128), AccountingError> {
        let mut lines = Vec::new();
        let mut total = 0_i128;
        for def in self.chart.accounts().filter(|d| d.kind() == kind) {
            let signed = balances.get(def.id()).copied().unwrap_or(0);
            if signed == 0 {
                continue;
            }
            let amount = Self::normal(kind, signed)?;
            total = total
                .checked_add(amount)
                .ok_or(DomainError::InvalidAmount)?;
            lines.push(ReportLine {
                account_id: def.id().clone(),
                name: def.name().to_owned(),
                kind,
                amount: self.money(amount),
            });
        }
        Ok((lines, total))
    }

    /// Every account with a balance on `as_of`, in the debit or credit column.
    pub fn trial_balance(&self, as_of: PostingDate) -> Result<TrialBalance, AccountingError> {
        let balances = self.balances(|r| r.date <= as_of)?;
        let zero = self.money(0);
        let mut lines = Vec::new();
        let (mut debit, mut credit) = (0_i128, 0_i128);
        for def in self.chart.accounts() {
            let signed = balances.get(def.id()).copied().unwrap_or(0);
            if signed == 0 {
                continue;
            }
            let (d, c) = if signed > 0 {
                (signed, 0)
            } else {
                (0, signed.checked_neg().ok_or(DomainError::InvalidAmount)?)
            };
            debit = debit.checked_add(d).ok_or(DomainError::InvalidAmount)?;
            credit = credit.checked_add(c).ok_or(DomainError::InvalidAmount)?;
            lines.push(TrialBalanceLine {
                account_id: def.id().clone(),
                name: def.name().to_owned(),
                kind: def.kind(),
                debit: if d > 0 { self.money(d) } else { zero },
                credit: if c > 0 { self.money(c) } else { zero },
            });
        }
        Ok(TrialBalance {
            as_of,
            lines,
            total_debit: self.money(debit),
            total_credit: self.money(credit),
        })
    }

    /// Income and expenses dated `from..=to`, before any closing entry.
    pub fn income_statement(
        &self,
        from: PostingDate,
        to: PostingDate,
    ) -> Result<IncomeStatement, AccountingError> {
        if from > to {
            return Err(AccountingError::InvalidRange);
        }
        let balances = self.balances(|r| !r.closing && r.date >= from && r.date <= to)?;
        let (income, total_income) = self.lines(&balances, AccountType::Income)?;
        let (expenses, total_expenses) = self.lines(&balances, AccountType::Expense)?;
        let net = total_income
            .checked_sub(total_expenses)
            .ok_or(DomainError::InvalidAmount)?;
        Ok(IncomeStatement {
            from,
            to,
            income,
            expenses,
            total_income: self.money(total_income),
            total_expenses: self.money(total_expenses),
            net_income: self.money(net),
        })
    }

    /// Assets, liabilities and equity on `as_of`, with income less expenses
    /// not yet closed shown as current earnings.
    pub fn balance_sheet(&self, as_of: PostingDate) -> Result<BalanceSheet, AccountingError> {
        let balances = self.balances(|r| r.date <= as_of)?;
        let (assets, total_assets) = self.lines(&balances, AccountType::Asset)?;
        let (liabilities, total_liabilities) = self.lines(&balances, AccountType::Liability)?;
        let (equity, equity_accounts) = self.lines(&balances, AccountType::Equity)?;
        let (_, income) = self.lines(&balances, AccountType::Income)?;
        let (_, expenses) = self.lines(&balances, AccountType::Expense)?;
        let current = income
            .checked_sub(expenses)
            .ok_or(DomainError::InvalidAmount)?;
        let total_equity = equity_accounts
            .checked_add(current)
            .ok_or(DomainError::InvalidAmount)?;
        Ok(BalanceSheet {
            as_of,
            assets,
            liabilities,
            equity,
            current_earnings: self.money(current),
            total_assets: self.money(total_assets),
            total_liabilities: self.money(total_liabilities),
            total_equity: self.money(total_equity),
        })
    }

    /// Closes every income and expense balance dated on or before `through`
    /// into retained earnings with one entry `closing_id` dated `through`, and
    /// locks the period: later posts must be dated after `through`. Returns
    /// the closing entry, or `None` when there was nothing to close (the
    /// period is locked either way).
    pub fn close_period(
        &mut self,
        through: PostingDate,
        closing_id: TransactionId,
    ) -> Result<Option<LedgerEntry>, AccountingError> {
        if let Some(closed_through) = self.closed_through {
            if through <= closed_through {
                return Err(AccountingError::CloseNotAfterPrevious {
                    through,
                    closed_through,
                });
            }
        }
        if self.transaction_ids.contains(&closing_id) {
            return Err(DomainError::DuplicateTransaction(closing_id).into());
        }
        let balances = self.balances(|r| r.date <= through)?;
        let mut postings = Vec::new();
        let mut net_debit = 0_i128; // debits posted to temporary accounts, net
        for def in self.chart.accounts().filter(|d| d.kind().is_temporary()) {
            let signed = balances.get(def.id()).copied().unwrap_or(0);
            if signed == 0 {
                continue;
            }
            // Reverse the balance: a debit balance is credited, a credit balance debited.
            let amount = self.money(signed.checked_abs().ok_or(DomainError::InvalidAmount)?);
            let posting = if signed > 0 {
                crate::Posting::credit(def.id().clone(), amount)?
            } else {
                crate::Posting::debit(def.id().clone(), amount)?
            };
            net_debit = net_debit
                .checked_sub(signed)
                .ok_or(DomainError::InvalidAmount)?;
            postings.push(posting);
        }
        let entry = if postings.is_empty() {
            None
        } else {
            let retained = self.chart.retained_earnings().clone();
            // net_debit > 0: more debits than credits so far (a profit), so credit retained earnings.
            let amount = self.money(net_debit.checked_abs().ok_or(DomainError::InvalidAmount)?);
            match net_debit {
                n if n > 0 => postings.push(crate::Posting::credit(retained, amount)?),
                n if n < 0 => postings.push(crate::Posting::debit(retained, amount)?),
                _ => {}
            }
            let entry = LedgerEntry::try_new(closing_id, postings)?;
            let volume = self.volume_after(&entry)?;
            self.push(through, entry.clone(), true, volume)?;
            Some(entry)
        };
        self.closed_through = Some(through);
        Ok(entry)
    }
}
