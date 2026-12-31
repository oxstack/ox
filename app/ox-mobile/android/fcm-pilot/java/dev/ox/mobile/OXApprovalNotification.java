package dev.ox.mobile;

import android.app.KeyguardManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.os.Build;

import java.nio.charset.StandardCharsets;
import java.util.Map;
import java.util.UUID;

/** Displays a generic review notification for a versioned, data-only FCM approval. */
final class OXApprovalNotification {
    private static final String CHANNEL = "ox-approval-review";
    private static final String FORMAT = "ox_approval_review_v1";
    private static final String ACTION_FORMAT = "ox_approval_actions_v1";
    private static final int NOTIFICATION_ID = 1;
    private static final String LAUNCHER = "dev.gpui.mobile.GpuiInputActivity";

    private OXApprovalNotification() {}

    static void show(Context context, Map<String, String> data, long sentTime, int ttl) {
        if (data.size() != 3) return;
        String format = data.get("ox_format");
        boolean withActions = ACTION_FORMAT.equals(format);
        if (!withActions && !FORMAT.equals(format)) return;
        String reference = data.get(OXApprovalIntents.EXTRA_APPROVAL_REF);
        String hint = data.get(OXApprovalIntents.EXTRA_PAIRING_HINT);
        if (!OXApprovalIntents.canonical(reference) || !OXApprovalIntents.canonical(hint)) return;
        if (sentTime <= 0 || ttl <= 0) return;
        long age = Math.max(0L, System.currentTimeMillis() - sentTime);
        long remaining = ttl * 1000L - age;
        if (remaining <= 0) return;

        NotificationManager notifications = context.getSystemService(NotificationManager.class);
        if (notifications == null || !notifications.areNotificationsEnabled()) return;
        notifications.createNotificationChannel(new NotificationChannel(
                CHANNEL, "Approval requests", NotificationManager.IMPORTANCE_HIGH));

        // Filter identity is independent of Intent extras. Keep different
        // pairings and requests in different intents without logging the refs.
        String key = key(reference, hint);
        Intent open = new Intent(OXApprovalIntents.ACTION_APPROVAL)
                .setClassName(context, LAUNCHER)
                .setIdentifier(key)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP)
                .putExtra(OXApprovalIntents.EXTRA_APPROVAL_REF, reference)
                .putExtra(OXApprovalIntents.EXTRA_PAIRING_HINT, hint);
        PendingIntent review = PendingIntent.getActivity(context, 0, open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_ONE_SHOT);
        Notification.Builder notice = new Notification.Builder(context, CHANNEL)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("OX needs your approval")
                .setContentText("Open OX to review this request.")
                .setContentIntent(review)
                .setAutoCancel(true)
                .setCategory(Notification.CATEGORY_MESSAGE)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setOnlyAlertOnce(true)
                .setTimeoutAfter(remaining);
        if (withActions && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            KeyguardManager keyguard = context.getSystemService(KeyguardManager.class);
            if (keyguard != null && keyguard.isDeviceSecure()) {
                notice.addAction(action(context, key, reference, hint, OXApprovalActionActivity.ALLOW_ONCE,
                        android.R.drawable.ic_menu_add, "Allow once"));
                notice.addAction(action(context, key, reference, hint, OXApprovalActionActivity.DENY,
                        android.R.drawable.ic_menu_close_clear_cancel, "Deny"));
            }
        }
        try {
            notifications.notify(key, NOTIFICATION_ID, notice.build());
        } catch (SecurityException ignored) {
            // The permission can be revoked after the settings check.
        }
    }

    static void cancel(Context context, String reference, String hint) {
        NotificationManager notifications = context.getSystemService(NotificationManager.class);
        if (notifications != null) notifications.cancel(key(reference, hint), NOTIFICATION_ID);
    }

    private static String key(String reference, String hint) {
        return UUID.nameUUIDFromBytes(
                (reference + hint).getBytes(StandardCharsets.US_ASCII)).toString();
    }

    @android.annotation.TargetApi(Build.VERSION_CODES.S)
    private static Notification.Action action(Context context, String key,
            String reference, String hint, int decision, int icon, String label) {
        Intent open = new Intent(context, OXApprovalActionActivity.class)
                .setIdentifier(key + ":" + decision)
                .putExtra(OXApprovalActionActivity.EXTRA_DECISION, decision)
                .putExtra(OXApprovalIntents.EXTRA_APPROVAL_REF, reference)
                .putExtra(OXApprovalIntents.EXTRA_PAIRING_HINT, hint);
        PendingIntent pending = PendingIntent.getActivity(context, 0, open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_ONE_SHOT);
        return new Notification.Action.Builder(icon, label, pending)
                .setAuthenticationRequired(true)
                .build();
    }
}
