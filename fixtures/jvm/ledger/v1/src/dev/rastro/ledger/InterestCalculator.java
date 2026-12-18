package dev.rastro.ledger;

/** Interest over accounting periods. */
final class InterestCalculator {
    private static final int[] DAYS_IN_PERIOD = {0, 30, 91, 365};

    long dailyInterest(long balance, int basisPoints, int period) {
        long days = DAYS_IN_PERIOD[period % DAYS_IN_PERIOD.length];
        return balance * basisPoints / 10_000 / days;
    }
}
