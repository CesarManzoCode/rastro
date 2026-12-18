package dev.rastro.ledger;

/** Sequence numbers of the journal entries, which must have no gaps. */
final class AuditLog {
    private int lastSequence;

    void append(int sequence) {
        if (sequence != lastSequence + 1) {
            throw new IllegalStateException("audit sequence gap: expected " + (lastSequence + 1) + ", got "
                    + sequence);
        }
        lastSequence = sequence;
    }
}
