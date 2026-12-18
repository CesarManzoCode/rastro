package dev.rastro.ledger;

/** Small argument checks shared by the ledger; R8 inlines them into their callers. */
final class Validation {
    private Validation() {
    }

    static long requirePositive(long value, String what) {
        if (value <= 0) {
            throw new IllegalArgumentException(what + " must be positive, got " + value);
        }
        return value;
    }
}
