package dev.rastro.ledger;

import java.util.ArrayList;
import java.util.List;

/** Runs recurring tasks on ticks. */
final class Scheduler {
    interface Task {
        void run(int tick);
    }

    private final List<Task> tasks = new ArrayList<>();

    void add(Task task) {
        tasks.add(task);
    }

    void runUntil(int ticks) {
        for (int tick = 1; tick <= ticks; tick++) {
            for (Task task : tasks) {
                task.run(tick);
            }
        }
    }

    static Scheduler recurringPayments(int maxTick) {
        Scheduler scheduler = new Scheduler();
        scheduler.add(new Task() {
            private int attempts;

            @Override
            public void run(int tick) {
                attempts++;
                if (tick > maxTick) {
                    throw new IllegalStateException("recurring payment retried " + attempts + " times at tick "
                            + tick);
                }
            }
        });
        return scheduler;
    }
}
