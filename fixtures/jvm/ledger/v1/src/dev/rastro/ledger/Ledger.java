package dev.rastro.ledger;

import java.util.List;

/** Transfers between accounts, recorded in the journal and the audit log. */
final class Ledger {
    final AccountStore store;
    final Journal journal = new Journal();
    final AuditLog audit = new AuditLog();
    private boolean locked;

    Ledger(AccountStore store) {
        this.store = store;
    }

    static Ledger sample() {
        Ledger ledger = new Ledger(AccountStore.sample());
        ledger.transfer(1, 2, Money.of("USD", 300));
        ledger.transfer(1, 2, Money.of("USD", 200));
        return ledger;
    }

    void lock() {
        locked = true;
    }

    void transfer(int from, int to, Money amount) {
        ensureUnlocked();
        Account source = store.require(from);
        Account target = store.require(to);
        source.withdraw(amount);
        target.deposit(amount);
        journal.record(new Journal.Entry(from, to, amount.cents, amount.cents));
        audit.append(journal.size());
    }

    void refund(int accountId, Money amount) {
        Account account = store.require(accountId);
        settle(account, amount);
    }

    void reverse(int entryIndex) {
        Journal.Entry entry = journal.entryAt(entryIndex);
        refund(entry.to, Money.of("USD", entry.credit));
    }

    void adjust(int from, int to, long debit, long credit) {
        ensureUnlocked();
        journal.record(new Journal.Entry(from, to, debit, credit));
    }

    void recordExternal(int sequence) {
        audit.append(sequence);
    }

    int replay(int extra) {
        Journal.Cursor cursor = journal.cursor();
        int seen = 0;
        for (int i = 0; i < journal.size() + extra; i++) {
            cursor.next();
            seen++;
        }
        return seen;
    }

    long postAll(List<Object> items) {
        long total = 0;
        for (Object item : items) {
            Account account = (Account) item;
            total += account.balance();
        }
        return total;
    }

    long rollup(int depth, long carried) {
        if (depth == 0) {
            throw new IllegalStateException("rollup reached the root with " + carried + " cents unassigned");
        }
        return rollup(depth - 1, carried + depth);
    }

    private void settle(Account account, Money amount) {
        account.withdraw(amount);
        journal.record(new Journal.Entry(account.id, 0, amount.cents, amount.cents));
    }

    private void ensureUnlocked() {
        if (locked) {
            throw new IllegalStateException("ledger is locked");
        }
    }
}
