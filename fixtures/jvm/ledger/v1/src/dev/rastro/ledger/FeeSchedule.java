package dev.rastro.ledger;

import java.util.List;

/** Fees charged per tier multiplier. */
final class FeeSchedule {
    private final List<Long> multipliers;

    FeeSchedule(List<Long> multipliers) {
        this.multipliers = multipliers;
    }

    long total(Money amount) {
        return multipliers.stream().mapToLong(multiplier -> amount.times(multiplier).cents).sum();
    }
}
