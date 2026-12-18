package dev.rastro.ledger;

import java.util.List;
import java.util.stream.Collectors;

/** Imports transfers from `from,to,currency,cents` lines. */
final class CsvImporter {
    /** One imported transfer. */
    static final class Row {
        final int from;
        final int to;
        final Money amount;

        Row(int from, int to, Money amount) {
            this.from = from;
            this.to = to;
            this.amount = amount;
        }
    }

    List<Row> importAll(List<String> lines) {
        return lines.stream().map(line -> {
            if (line.startsWith("#")) {
                throw new IllegalArgumentException("comment lines are not allowed: " + line);
            }
            return parseLine(line);
        }).collect(Collectors.toList());
    }

    Row parseLine(String line) {
        String[] columns = line.split(",");
        if (columns.length != 4) {
            throw new IllegalArgumentException("expected 4 columns, got " + columns.length + " in '" + line + "'");
        }
        int from = Integer.parseInt(columns[0].trim());
        int to = Integer.parseInt(columns[1].trim());
        return new Row(from, to, Money.of(columns[2].trim(), parseAmount(columns[3])));
    }

    private long parseAmount(String text) {
        return Long.parseLong(text.trim());
    }
}
