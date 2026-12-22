package dev.ox.mobile;

import android.app.Activity;
import android.database.Cursor;
import android.provider.OpenableColumns;
import android.content.ContentResolver;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.ref.WeakReference;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.SynchronousQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;

/** Returns the bytes of an attachment picked in the system document picker, or of a copied image. */
public final class OXImagePickerActivity extends Activity {
    private static final String REQUEST = "dev.ox.mobile.IMAGE_REQUEST";
    private static final int PICK_IMAGE = 9402;
    private static final int SUCCESS = 0;
    private static final int CANCELLED = 1;
    private static final int TOO_LARGE = 2;
    private static final int FAILED = 3;
    private static final int MAX_BYTES = 24 * 1024 * 1024;
    private static final String[] IMAGE_TYPES = {
        "image/png", "image/jpeg", "image/gif", "image/webp"
    };
    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    // A document provider may block. A cancelled read cannot queue more reads.
    private static final ThreadPoolExecutor READER = new ThreadPoolExecutor(
            0, 1, 30, TimeUnit.SECONDS, new SynchronousQueue<>());

    // This lease lives only on the main thread. After process death a restored
    // Activity has no lease. Configuration changes keep the same live lease.
    private static Request pending;
    private Request request;

    private static final class Request {
        final long id;
        final int budget;
        final boolean allFiles;
        String name;
        WeakReference<OXImagePickerActivity> activity = new WeakReference<>(null);
        boolean launched;
        boolean reading;

        Request(long id, int budget, boolean allFiles) {
            this.id = id;
            this.budget = budget;
            this.allFiles = allFiles;
        }
    }

    private static native void nativeResult(long request, int status, byte[] bytes, String name);

    public static void open(Activity activity, long id, int budget, boolean allFiles) {
        activity.runOnUiThread(() -> {
            if (id == 0 || budget <= 0 || budget > MAX_BYTES || pending != null
                    || activity.isFinishing() || activity.isDestroyed()) {
                nativeResult(id, FAILED, null, null);
                return;
            }
            Request opened = new Request(id, budget, allFiles);
            pending = opened;
            try {
                Intent intent = new Intent(activity, OXImagePickerActivity.class);
                intent.putExtra(REQUEST, id);
                activity.startActivity(intent);
            } catch (RuntimeException error) {
                complete(opened, FAILED, null);
            }
        });
    }

    /** Reads a copied image the way a picked one is read. False means there is none. */
    public static boolean paste(Activity activity, long id, int budget) {
        Uri uri = OxClipboard.image(activity);
        if (uri == null) return false;
        ContentResolver resolver = activity.getApplicationContext().getContentResolver();
        MAIN.post(() -> {
            if (id == 0 || budget <= 0 || budget > MAX_BYTES || pending != null) {
                nativeResult(id, FAILED, null, null);
                return;
            }
            Request pasted = new Request(id, budget, false);
            pasted.reading = true;
            pending = pasted;
            start(pasted, resolver, uri);
        });
        return true;
    }

    private static void start(Request selected, ContentResolver resolver, Uri uri) {
        try {
            READER.execute(() -> read(selected, resolver, uri));
        } catch (RejectedExecutionException error) {
            complete(selected, FAILED, null);
        }
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (pending == null || pending.id != getIntent().getLongExtra(REQUEST, 0)) {
            finish();
            return;
        }
        request = pending;
        request.activity = new WeakReference<>(this);
        if (request.launched) {
            return;
        }
        request.launched = true;
        Intent picker = new Intent(Intent.ACTION_OPEN_DOCUMENT)
                .addCategory(Intent.CATEGORY_OPENABLE)
                .setType(request.allFiles ? "*/*" : "image/*");
        if (!request.allFiles) {
            picker.putExtra(Intent.EXTRA_MIME_TYPES, IMAGE_TYPES);
        }
        try {
            startActivityForResult(picker, PICK_IMAGE);
        } catch (RuntimeException error) {
            complete(request, FAILED, null);
        }
    }

    @Override
    protected void onActivityResult(int code, int result, Intent data) {
        super.onActivityResult(code, result, data);
        if (code != PICK_IMAGE || request == null || request != pending || request.reading) {
            return;
        }
        if (result == RESULT_CANCELED) {
            complete(request, CANCELLED, null);
            return;
        }
        Uri uri = result == RESULT_OK && data != null ? data.getData() : null;
        if (uri == null || !ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())) {
            complete(request, FAILED, null);
            return;
        }

        request.reading = true;
        start(request, getApplicationContext().getContentResolver(), uri);
    }

    private static void read(Request selected, ContentResolver resolver, Uri uri) {
        try (InputStream input = resolver.openInputStream(uri)) {
            if (input == null) {
                MAIN.post(() -> complete(selected, FAILED, null));
                return;
            }
            if (selected.allFiles) {
                selected.name = "attachment";
                try (Cursor row = resolver.query(uri, new String[]{OpenableColumns.DISPLAY_NAME}, null, null, null)) {
                    if (row != null && row.moveToFirst() && !row.isNull(0)) {
                        selected.name = row.getString(0);
                    }
                }
            }
            byte[] chunk = new byte[65536];
            ByteArrayOutputStream output = new ByteArrayOutputStream(
                    Math.min(selected.budget, chunk.length));
            while (output.size() < selected.budget) {
                int count = input.read(chunk, 0, Math.min(chunk.length, selected.budget - output.size()));
                if (count < 0) {
                    deliver(selected, output.toByteArray());
                    return;
                }
                if (count == 0) {
                    throw new IOException("Image provider made no progress");
                }
                output.write(chunk, 0, count);
            }
            if (input.read() == -1) {
                deliver(selected, output.toByteArray());
            } else {
                MAIN.post(() -> complete(selected, TOO_LARGE, null));
            }
        } catch (IOException | RuntimeException error) {
            MAIN.post(() -> complete(selected, FAILED, null));
        }
    }

    private static void deliver(Request selected, byte[] bytes) {
        MAIN.post(() -> complete(selected, SUCCESS, bytes));
    }

    private static void complete(Request selected, int status, byte[] bytes) {
        if (pending != selected) {
            return;
        }
        pending = null;
        OXImagePickerActivity activity = selected.activity.get();
        if (activity != null && !activity.isFinishing()) {
            activity.finish();
        }
        nativeResult(selected.id, status, bytes, selected.name);
    }

    @Override
    protected void onDestroy() {
        if (request != null && request.activity.get() == this && isFinishing()) {
            complete(request, CANCELLED, null);
        }
        super.onDestroy();
    }
}
