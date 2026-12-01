package dev.ox.mobile;

import java.lang.ref.WeakReference;
import java.util.List;

import android.app.Activity;
import android.os.Build;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.WindowInsetsAnimation;

/**
 * Reports the software-keyboard inset of the window to the GPUI application.
 *
 * An app that targets API 35 or newer is laid out edge-to-edge: the window no
 * longer shrinks for the keyboard, so its height is only visible as
 * {@code WindowInsets.Type.ime()}. The pinned GPUI host reports the system bars
 * and leaves the IME inset empty, so OX samples it here and tells Rust when it
 * changes.
 *
 * The listener sits on a zero-sized view that this class adds to the window, so
 * it neither replaces nor depends on any listener the host installs elsewhere.
 */
public final class OxKeyboardInset {
    private static WeakReference<InsetView> current = new WeakReference<>(null);

    private OxKeyboardInset() {}

    public static void install(Activity activity) {
        // Android 15 enforces edge-to-edge for apps targeting API 35 or later.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.VANILLA_ICE_CREAM) return;
        activity.runOnUiThread(() -> attach(activity));
    }

    private static void attach(Activity activity) {
        if (activity.isFinishing() || activity.isDestroyed()) return;
        InsetView previous = current.get();
        if (previous != null && previous.getContext() == activity && previous.isAttachedToWindow()) {
            return;
        }
        InsetView view = new InsetView(activity);
        current = new WeakReference<>(view);
        activity.addContentView(view, new ViewGroup.LayoutParams(0, 0));
        view.requestApplyInsets();
        view.report(view.getRootWindowInsets());
    }

    private static final class InsetView extends View {
        private int last = -1;

        InsetView(Activity activity) {
            super(activity);
            setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            setOnApplyWindowInsetsListener((target, insets) -> {
                report(insets);
                return insets;
            });
            // Track IME animation frames smoothly on Android 15+ so the composer
            // and Done bar glide with the software keyboard instead of snapping.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setWindowInsetsAnimationCallback(
                        new WindowInsetsAnimation.Callback(
                                WindowInsetsAnimation.Callback.DISPATCH_MODE_CONTINUE_ON_SUBTREE) {
                            @Override
                            public WindowInsets onProgress(
                                    WindowInsets insets,
                                    List<WindowInsetsAnimation> runningAnimations) {
                                report(insets);
                                return insets;
                            }
                        });
            }
        }

        void report(WindowInsets insets) {
            if (current.get() != this) return;
            int bottom = insets == null ? 0 : insets.getInsets(WindowInsets.Type.ime()).bottom;
            if (bottom != last) {
                last = bottom;
                nativeBottom(bottom);
            }
        }
    }

    private static native void nativeBottom(int bottom);
}
