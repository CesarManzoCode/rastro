package dev.rastro.ledger;

import java.util.Objects;

/** Writes the journal as a plain-text statement. */
final class StatementExporter {
    interface LineFormatter {
        String format(Journal.Entry entry, String memo);
    }

    private final Journal journal;
    private boolean locked;

    StatementExporter(Journal journal) {
        this.journal = journal;
    }

    void lock() {
        locked = true;
    }

    String export(String memo) {
        if (locked) {
            throw new IllegalStateException("ledger is locked");
        }
        LineFormatter formatter = new LineFormatter() {
            @Override
            public String format(Journal.Entry entry, String note) {
                return entry.from + " -> " + entry.to + " " + entry.credit + " "
                        + Objects.requireNonNull(note, "memo").trim();
            }
        };
        StringBuilder out = new StringBuilder();
        Journal.Cursor cursor = journal.cursor();
        while (cursor.hasNext()) {
            out.append(formatter.format(cursor.next(), memo)).append('\n');
        }
        return out.toString();
    }

    String period(int fromMonth, int toMonth) {
        if (fromMonth > toMonth) {
            throw new IllegalArgumentException("statement period " + fromMonth + ".." + toMonth + " is reversed");
        }
        return fromMonth + ".." + toMonth;
    }
}
