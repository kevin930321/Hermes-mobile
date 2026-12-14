package io.github.kevin930321.hermesmobile;

import android.app.Activity;
import android.app.Fragment;
import android.content.Intent;
import android.os.Bundle;

/**
 * The one thing native code cannot do from a NativeActivity: receive an activity result. The
 * system file manager (ACTION_OPEN_DOCUMENT) answers through onActivityResult, so this headless
 * fragment starts it and keeps the answer until the Rust side asks for it with take().
 * Everything else (building the intent, reading the files) stays in Rust.
 */
public class Picker extends Fragment {
    private static final int REQUEST = 7301;
    private static final Object LOCK = new Object();
    private static Intent answer;
    private static boolean answered;
    private static Intent pending;

    /** Open the system picker for intent; the answer is kept for take(). */
    public static void open(Activity activity, Intent intent) {
        synchronized (LOCK) {
            pending = intent;
            answered = false;
            answer = null;
        }
        activity.runOnUiThread(() -> {
            Picker picker = new Picker();
            activity.getFragmentManager().beginTransaction().add(picker, "hermes-picker").commitAllowingStateLoss();
        });
    }

    /** The picker's answer once there is one: the result intent, or an empty intent when cancelled. Null while waiting. */
    public static Intent take() {
        synchronized (LOCK) {
            if (!answered) {
                return null;
            }
            answered = false;
            Intent result = answer != null ? answer : new Intent();
            answer = null;
            return result;
        }
    }

    @Override
    public void onCreate(Bundle state) {
        super.onCreate(state);
        Intent intent;
        synchronized (LOCK) {
            intent = pending;
            pending = null;
        }
        if (intent != null) {
            startActivityForResult(intent, REQUEST);
        }
    }

    @Override
    public void onActivityResult(int request, int result, Intent data) {
        if (request != REQUEST) {
            return;
        }
        synchronized (LOCK) {
            answer = result == Activity.RESULT_OK ? data : null;
            answered = true;
        }
        if (getFragmentManager() != null) {
            getFragmentManager().beginTransaction().remove(this).commitAllowingStateLoss();
        }
    }
}
