package dev.rastro.ledger;

/** An amount of cents in one currency. */
final class Money {
    final String currency;
    final long cents;

    private Money(String currency, long cents) {
        this.currency = currency;
        this.cents = cents;
    }

    static Money of(String currency, long cents) {
        Validation.requirePositive(cents, "amount");
        return new Money(currency, cents);
    }

    Money plus(Money other) {
        if (!currency.equals(other.currency)) {
            throw new IllegalArgumentException("cannot add " + other.currency + " to " + currency);
        }
        return new Money(currency, cents + other.cents);
    }

    Money times(long factor) {
        return new Money(currency, Math.multiplyExact(cents, factor));
    }

    @Override
    public String toString() {
        return cents + " " + currency;
    }
}
