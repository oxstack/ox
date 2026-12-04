package dev.ox.mobile;

import java.lang.ref.WeakReference;

import android.app.Activity;
import android.content.res.Configuration;
import android.util.DisplayMetrics;
import android.util.TypedValue;
import android.view.View;
import android.view.ViewGroup;

/** Applies Android's SP conversion and reports configuration changes to GPUI. */
public final class OxTextScale {
    private static WeakReference<View> current = new WeakReference<>(null);

    private OxTextScale() {}

    public static float baseSize(Activity activity) {
        DisplayMetrics metrics = activity.getResources().getDisplayMetrics();
        if (!Float.isFinite(metrics.density) || metrics.density <= 0f) return 16f;
        return TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 16f, metrics) / metrics.density;
    }

    public static void watch(Activity activity) {
        activity.runOnUiThread(() -> {
            if (activity.isFinishing() || activity.isDestroyed()) return;
            View previous = current.get();
            if (previous != null && previous.getContext() == activity && previous.isAttachedToWindow()) {
                return;
            }
            View watcher = new View(activity) {
                @Override
                protected void onAttachedToWindow() {
                    super.onAttachedToWindow();
                    changed();
                }

                @Override
                protected void onConfigurationChanged(Configuration configuration) {
                    super.onConfigurationChanged(configuration);
                    changed();
                }
            };
            watcher.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            current = new WeakReference<>(watcher);
            activity.addContentView(watcher, new ViewGroup.LayoutParams(0, 0));
        });
    }

    private static native void changed();
}
