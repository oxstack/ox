package dev.ox.mobile;

import android.app.Activity;
import android.app.AlertDialog;
import android.os.Looper;
import android.text.InputType;
import android.view.View;
import android.view.WindowManager;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;

/** Opt-in native prototype. Rust handles pairing and owns the result. */
public final class NativePairing {
    private NativePairing() {}

    public static String[] prompt(Activity activity) {
        if (Looper.myLooper() == Looper.getMainLooper()) return null;
        CompletableFuture<String[]> result = new CompletableFuture<>();
        activity.runOnUiThread(() -> {
            if (activity.isFinishing() || activity.isDestroyed()) {
                result.complete(null);
                return;
            }
            LinearLayout fields = new LinearLayout(activity);
            fields.setOrientation(LinearLayout.VERTICAL);
            int padding = Math.round(24 * activity.getResources().getDisplayMetrics().density);
            fields.setPadding(padding, padding / 2, padding, 0);
            EditText host = field(activity, fields, "Host address or invitation link",
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
            EditText code = field(activity, fields, "Pairing code",
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
            TextView help = new TextView(activity);
            help.setText("Leave the code blank for an invitation link or an open pairing window.");
            fields.addView(help);
            ScrollView scroll = new ScrollView(activity);
            scroll.addView(fields);

            AlertDialog dialog = new AlertDialog.Builder(activity)
                .setTitle("Pair with OX host")
                .setView(scroll)
                .setNegativeButton("Cancel", null)
                .setPositiveButton("Pair", null)
                .create();
            dialog.setOnDismissListener(unused -> result.complete(null));
            dialog.show();
            if (dialog.getWindow() != null) {
                dialog.getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
            }
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener(unused -> {
                String address = host.getText().toString().trim();
                if (address.isEmpty()) {
                    host.setError("Enter a host address or paste an invitation link.");
                    host.requestFocus();
                    return;
                }
                result.complete(new String[] { address, code.getText().toString() });
                host.getText().clear();
                code.getText().clear();
                dialog.dismiss();
            });
        });
        try {
            return result.get();
        } catch (InterruptedException error) {
            Thread.currentThread().interrupt();
            return null;
        } catch (ExecutionException error) {
            return null;
        }
    }

    public static void showError(Activity activity, String message) {
        activity.runOnUiThread(() -> {
            if (!activity.isFinishing() && !activity.isDestroyed()) {
                new AlertDialog.Builder(activity)
                    .setTitle("Pairing failed")
                    .setMessage(message)
                    .setPositiveButton("OK", null)
                    .show();
            }
        });
    }

    private static EditText field(Activity activity, LinearLayout fields, String label, int type) {
        TextView title = new TextView(activity);
        title.setText(label);
        EditText edit = new EditText(activity);
        edit.setId(View.generateViewId());
        edit.setSingleLine(true);
        edit.setInputType(type);
        edit.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        edit.setSaveEnabled(false);
        title.setLabelFor(edit.getId());
        fields.addView(title);
        fields.addView(edit);
        return edit;
    }
}
