package dev.rastro.ledger;

/** A ledger account with a balance in a single currency. */
final class Account {
    final int id;
    final String owner;
    final String currency;
    private long balance;
    private boolean open = true;

    Account(int id, String owner, String currency, long balance) {
        this.id = id;
        this.owner = owner;
        this.currency = currency;
        this.balance = balance;
    }

    void close() {
        open = false;
    }

    long balance() {
        return balance;
    }

    void deposit(Money amount) {
        ensureOpen();
        if (!currency.equals(amount.currency)) {
            throw new IllegalArgumentException("account " + id + " holds " + currency + ", cannot deposit "
                    + amount.currency);
        }
        balance = Math.addExact(balance, amount.cents);
    }

    void withdraw(Money amount) {
        ensureOpen();
        if (amount.cents > balance) {
            throw new LedgerException("insufficient funds in account " + id + ": balance " + balance
                    + ", requested " + amount.cents);
        }
        balance -= amount.cents;
    }

    private void ensureOpen() {
        if (!open) {
            throw new IllegalStateException("account " + id + " is closed");
        }
    }
}
