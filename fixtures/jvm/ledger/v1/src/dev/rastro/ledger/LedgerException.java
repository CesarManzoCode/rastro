package dev.rastro.ledger;

/** A business rule of the ledger was broken. */
class LedgerException extends RuntimeException {
    LedgerException(String message) {
        super(message);
    }
}
