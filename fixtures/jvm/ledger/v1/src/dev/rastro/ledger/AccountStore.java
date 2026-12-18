package dev.rastro.ledger;

import java.util.HashMap;
import java.util.Map;

/** In-memory accounts by id. */
final class AccountStore {
    private final Map<Integer, Account> accounts = new HashMap<>();
    private int nextId = 1;

    Account open(String owner, String currency, long balance) {
        Account account = new Account(nextId++, owner, currency, balance);
        accounts.put(account.id, account);
        return account;
    }

    Account require(int id) {
        Account account = accounts.get(id);
        if (account == null) {
            throw new IllegalArgumentException("no account with id " + id);
        }
        return account;
    }

    static AccountStore sample() {
        AccountStore store = new AccountStore();
        store.open("alice", "USD", 10_000);
        store.open("bob", "USD", 500);
        store.open("carol", "EUR", 2_000);
        store.open("dave", "USD", 0).close();
        return store;
    }
}
