package dev.rastro.ledger;

/** Interest over accounting periods. */
final class InterestCalculator {
    /** How a yearly rate spreads over a period. R8 unboxes it into an int and synthesizes utility classes. */
    enum Accrual { NONE, PRORATED, YEARLY }

    private static final int[] DAYS_IN_PERIOD = {0, 30, 91, 365};

    long dailyInterest(long balance, int basisPoints, int period) {
        Accrual accrual = basisPoints == 0 ? Accrual.NONE : period < 0 ? Accrual.YEARLY : Accrual.PRORATED;
        long yearly = balance * basisPoints / 10_000;
        switch (accrual) {
            case NONE:
                return 0;
            case YEARLY:
                return yearly / 365;
            default:
                long days = DAYS_IN_PERIOD[period % DAYS_IN_PERIOD.length];
                return yearly / days;
        }
    }
}
