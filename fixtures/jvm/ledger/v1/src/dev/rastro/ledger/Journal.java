package dev.rastro.ledger;

import java.util.Arrays;
import java.util.NoSuchElementException;

/** Double-entry journal of transfers. */
final class Journal {
    /** One balanced entry. */
    static final class Entry {
        final int from;
        final int to;
        final long debit;
        final long credit;

        Entry(int from, int to, long debit, long credit) {
            if (debit != credit) {
                throw new LedgerException("unbalanced entry " + from + "->" + to + ": debit " + debit
                        + " != credit " + credit);
            }
            this.from = from;
            this.to = to;
            this.debit = debit;
            this.credit = credit;
        }
    }

    /** Walks the entries recorded so far. */
    final class Cursor {
        private int position;

        boolean hasNext() {
            return position < size;
        }

        Entry next() {
            if (!hasNext()) {
                throw new NoSuchElementException("journal cursor exhausted after " + position + " entries");
            }
            return entries[position++];
        }
    }

    private Entry[] entries = new Entry[4];
    private int size;

    void record(Entry entry) {
        if (size == entries.length) {
            entries = Arrays.copyOf(entries, size * 2);
        }
        entries[size++] = entry;
    }

    Entry entryAt(int index) {
        return entries[index];
    }

    int size() {
        return size;
    }

    Cursor cursor() {
        return new Cursor();
    }
}
