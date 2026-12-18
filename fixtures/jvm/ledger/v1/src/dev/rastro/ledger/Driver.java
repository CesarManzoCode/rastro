package dev.rastro.ledger;

import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Runs one case of the ledger by id and param, catches what it throws and prints one JSON line
 * {@code {"type","message","frames":[{"module","function","source","line"}]}} with the frames of
 * {@link Throwable#getStackTrace()} (innermost first).
 *
 * <p>{@code --list} prints {@code {"cases":[{"id","bug"}],"twins":[[bug,bug]]}}.
 */
public final class Driver {
    /** Case id and the throw site (bug) it reaches; several cases reach a bug by other paths. */
    private static final String[][] CASES = {
        {"account-missing", "account-missing"},
        {"account-closed", "account-closed"},
        {"insufficient-funds", "insufficient-funds"},
        {"insufficient-funds-refund", "insufficient-funds"},
        {"negative-amount", "negative-amount"},
        {"csv-negative", "negative-amount"},
        {"money-plus", "money-plus"},
        {"deposit-currency", "deposit-currency"},
        {"rate-missing", "rate-missing"},
        {"divide-by-zero", "divide-by-zero"},
        {"array-index", "array-index"},
        {"null-memo", "null-memo"},
        {"csv-columns", "csv-columns"},
        {"csv-columns-direct", "csv-columns"},
        {"csv-number", "csv-number"},
        {"csv-comment", "csv-comment"},
        {"budget-exceeded", "budget-exceeded"},
        {"budget-unknown", "budget-unknown"},
        {"schedule-anon", "schedule-anon"},
        {"cursor-exhausted", "cursor-exhausted"},
        {"entry-unbalanced", "entry-unbalanced"},
        {"fee-overflow", "fee-overflow"},
        {"audit-gap", "audit-gap"},
        {"statement-period", "statement-period"},
        {"class-cast", "class-cast"},
        {"rollup-root", "rollup-root"},
        {"locked-post", "locked-post"},
        {"locked-export", "locked-export"},
    };

    /** Distinct bugs that throw the same type with the same message. */
    private static final String[][] TWINS = {
        {"locked-post", "locked-export"},
    };

    private Driver() {
    }

    public static void main(String[] args) {
        if (args.length == 1 && args[0].equals("--list")) {
            System.out.println(listJson());
            return;
        }
        if (args.length != 2 || !known(args[0])) {
            System.err.println("usage: Driver <case> <param> | --list");
            System.exit(2);
        }
        String id = args[0];
        int param = Integer.parseInt(args[1]);
        try {
            run(id, param);
        } catch (Throwable thrown) {
            System.out.println(throwableJson(thrown));
            return;
        }
        System.err.println("case " + id + " did not throw");
        System.exit(3);
    }

    private static boolean known(String id) {
        for (String[] c : CASES) {
            if (c[0].equals(id)) {
                return true;
            }
        }
        return false;
    }

    private static void run(String id, int param) {
        Ledger ledger = Ledger.sample();
        switch (id) {
            case "account-missing" -> ledger.transfer(1, 90 + param, Money.of("USD", 100));
            case "account-closed" -> ledger.transfer(1, 4, Money.of("USD", 100 * param));
            case "insufficient-funds" -> ledger.transfer(2, 1, Money.of("USD", 5_000L * param));
            case "insufficient-funds-refund" -> ledger.refund(2, Money.of("USD", 7_000L * param));
            case "negative-amount" -> Money.of("USD", -param);
            case "csv-negative" -> new CsvImporter().parseLine("1,2,USD,-" + param);
            case "money-plus" -> Money.of("USD", param).plus(Money.of("EUR", param));
            case "deposit-currency" -> ledger.transfer(1, 3, Money.of("USD", 10L * param));
            case "rate-missing" -> new CurrencyConverter().convert(Money.of("USD", 100), param % 2 == 0 ? "MXN" : "GBP");
            case "divide-by-zero" -> new InterestCalculator().dailyInterest(10_000, 250, param * 4);
            case "array-index" -> ledger.reverse(10 + param);
            case "null-memo" -> new StatementExporter(ledger.journal).export(param > 0 ? null : "paid");
            case "csv-columns" -> new CsvImporter().importAll(List.of("1,2,USD,100", "1,2,USD"));
            case "csv-columns-direct" -> new CsvImporter().parseLine("1;2;USD;" + param);
            case "csv-number" -> new CsvImporter().importAll(List.of("1,2,USD,1O" + param));
            case "csv-comment" -> new CsvImporter().importAll(List.of("# export " + param, "1,2,USD,100"));
            case "budget-exceeded" -> {
                Map<String, Long> spending = new LinkedHashMap<>();
                spending.put("food", 100L);
                spending.put("rent", 1_000L + param);
                new Budget().limit("food", 500).limit("rent", 1_000).check(spending);
            }
            case "budget-unknown" -> new Budget().limit("rent", 1_000).requireCategories(
                    Arrays.asList("rent", "travel-" + param));
            case "schedule-anon" -> Scheduler.recurringPayments(param).runUntil(param + 2);
            case "cursor-exhausted" -> ledger.replay(param);
            case "entry-unbalanced" -> ledger.adjust(1, 2, 100, 100 - param);
            case "fee-overflow" -> new FeeSchedule(List.of(1L, 2L, Long.MAX_VALUE / param)).total(
                    Money.of("USD", 100L * param));
            case "audit-gap" -> ledger.recordExternal(ledger.journal.size() + 1 + param);
            case "statement-period" -> new StatementExporter(ledger.journal).period(12, param);
            case "class-cast" -> ledger.postAll(List.of(ledger.store.require(1), "account-" + param));
            case "rollup-root" -> ledger.rollup(param + 1, 0);
            case "locked-post" -> {
                ledger.lock();
                ledger.transfer(1, 2, Money.of("USD", param));
            }
            case "locked-export" -> {
                StatementExporter exporter = new StatementExporter(ledger.journal);
                exporter.lock();
                exporter.export("month " + param);
            }
            default -> throw new AssertionError(id);
        }
    }

    private static String listJson() {
        StringBuilder out = new StringBuilder("{\"cases\":[");
        for (int i = 0; i < CASES.length; i++) {
            if (i > 0) {
                out.append(',');
            }
            out.append("{\"id\":").append(quote(CASES[i][0])).append(",\"bug\":").append(quote(CASES[i][1]))
                    .append('}');
        }
        out.append("],\"twins\":[");
        for (int i = 0; i < TWINS.length; i++) {
            if (i > 0) {
                out.append(',');
            }
            out.append('[').append(quote(TWINS[i][0])).append(',').append(quote(TWINS[i][1])).append(']');
        }
        return out.append("]}").toString();
    }

    private static String throwableJson(Throwable thrown) {
        StringBuilder out = new StringBuilder("{\"type\":").append(quote(thrown.getClass().getName()))
                .append(",\"message\":").append(quote(thrown.getMessage())).append(",\"frames\":[");
        StackTraceElement[] frames = thrown.getStackTrace();
        for (int i = 0; i < frames.length; i++) {
            if (i > 0) {
                out.append(',');
            }
            StackTraceElement frame = frames[i];
            out.append("{\"module\":").append(quote(frame.getClassName()))
                    .append(",\"function\":").append(quote(frame.getMethodName()))
                    .append(",\"source\":").append(quote(frame.getFileName()))
                    .append(",\"line\":").append(frame.getLineNumber()).append('}');
        }
        return out.append("]}").toString();
    }

    private static String quote(String text) {
        if (text == null) {
            return "null";
        }
        StringBuilder out = new StringBuilder("\"");
        for (int i = 0; i < text.length(); i++) {
            char c = text.charAt(i);
            switch (c) {
                case '"' -> out.append("\\\"");
                case '\\' -> out.append("\\\\");
                case '\n' -> out.append("\\n");
                case '\r' -> out.append("\\r");
                case '\t' -> out.append("\\t");
                default -> {
                    if (c < 0x20) {
                        out.append(String.format("\\u%04x", (int) c));
                    } else {
                        out.append(c);
                    }
                }
            }
        }
        return out.append('"').toString();
    }
}
