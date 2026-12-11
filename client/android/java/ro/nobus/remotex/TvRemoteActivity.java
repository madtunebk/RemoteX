package ro.nobus.remotex;

import android.app.NativeActivity;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Insets;
import android.graphics.Matrix;
import android.media.ExifInterface;
import android.net.Uri;
import android.os.Build;
import android.os.VibrationEffect;
import android.os.Vibrator;
import android.os.VibratorManager;
import android.provider.Settings;
import android.util.Log;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.util.concurrent.atomic.AtomicBoolean;

public class TvRemoteActivity extends NativeActivity {
    private static final String TAG = "RemoteX";
    private static final int REQ_PICK_IMAGE = 1001;
    private static final int MAX_DIM = 1024;

    private final AtomicBoolean canGoBack = new AtomicBoolean(false);
    private final AtomicBoolean backPending = new AtomicBoolean(false);
    private final AtomicBoolean memoryTrimmed = new AtomicBoolean(false);
    private final AtomicBoolean photoPickerDone = new AtomicBoolean(false);
    private final AtomicBoolean activityPaused = new AtomicBoolean(false);
    private final AtomicBoolean insetsDirty = new AtomicBoolean(true);
    private volatile long lastInsetsPacked = 0L;
    private OnBackInvokedCallback backCallback;
    private boolean backCallbackRegistered = false;
    private boolean insetsListenerAttached = false;

    @Override
    protected void onResume() {
        super.onResume();
        activityPaused.set(false);
        insetsDirty.set(true);
        attachInsetsListener();
    }

    @Override
    protected void onPause() {
        activityPaused.set(true);
        super.onPause();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            attachInsetsListener();
            insetsDirty.set(true);
        }
    }

    @SuppressWarnings("deprecation")
    private void attachInsetsListener() {
        if (insetsListenerAttached) return;
        Window w = getWindow();
        if (w == null) return;
        View decor = w.getDecorView();
        if (decor == null) return;
        insetsListenerAttached = true;
        decor.setOnApplyWindowInsetsListener(new View.OnApplyWindowInsetsListener() {
            @Override
            public WindowInsets onApplyWindowInsets(View v, WindowInsets wi) {
                long packed = packInsets(wi);
                if (packed != 0L && packed != lastInsetsPacked) {
                    lastInsetsPacked = packed;
                    insetsDirty.set(true);
                }
                return v.onApplyWindowInsets(wi);
            }
        });
    }

    @SuppressWarnings("deprecation")
    private long packInsets(WindowInsets wi) {
        if (wi == null) return 0L;
        int topPx;
        int bottomPx;
        if (Build.VERSION.SDK_INT >= 30) {
            Insets ins = wi.getInsets(
                    WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            topPx = ins.top;
            bottomPx = ins.bottom;
        } else {
            topPx = wi.getSystemWindowInsetTop();
            bottomPx = wi.getSystemWindowInsetBottom();
        }
        float density = getResources().getDisplayMetrics().density;
        if (density <= 0f) density = 1f;
        long topDp = Math.max(0L, Math.min(120L, Math.round(topPx / density)));
        long bottomDp = Math.max(0L, Math.min(120L, Math.round(bottomPx / density)));
        return (topDp << 32) | (bottomDp & 0xffffffffL);
    }

    /** Called from Rust via JNI to check if Android put the activity in the background. */
    public boolean isActivityPaused() {
        return activityPaused.get();
    }

    /** Called from Rust via JNI to check if Android reported new WindowInsets. */
    public boolean consumeInsetsDirty() {
        return insetsDirty.getAndSet(false);
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        if (level >= TRIM_MEMORY_RUNNING_LOW || level == TRIM_MEMORY_UI_HIDDEN) {
            memoryTrimmed.set(true);
        }
    }

    /** Called from Rust via JNI to check if Android requested memory trimming. */
    public boolean consumeMemoryTrim() {
        return memoryTrimmed.getAndSet(false);
    }

    /** Called from Rust via JNI to check if the native photo picker finished or was cancelled. */
    public boolean consumePhotoPickerDone() {
        return photoPickerDone.getAndSet(false);
    }

    /** Called from Rust via JNI when UI has an internal screen/tab to navigate back from. */
    public void setCanGoBack(final boolean enabled) {
        canGoBack.set(enabled);
        if (Build.VERSION.SDK_INT >= 33) {
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    if (backCallback == null) {
                        backCallback = new OnBackInvokedCallback() {
                            @Override
                            public void onBackInvoked() {
                                backPending.set(true);
                            }
                        };
                    }
                    OnBackInvokedDispatcher disp = getOnBackInvokedDispatcher();
                    if (enabled && !backCallbackRegistered) {
                        disp.registerOnBackInvokedCallback(
                                OnBackInvokedDispatcher.PRIORITY_DEFAULT, backCallback);
                        backCallbackRegistered = true;
                    } else if (!enabled && backCallbackRegistered) {
                        disp.unregisterOnBackInvokedCallback(backCallback);
                        backCallbackRegistered = false;
                    }
                }
            });
        }
    }

    /** Called from Rust via JNI to consume a pending Android Back gesture/button press. */
    public boolean consumeBackPress() {
        return backPending.getAndSet(false);
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        if (canGoBack.get()) {
            backPending.set(true);
        } else {
            super.onBackPressed();
        }
    }

    /** Called from Rust via JNI to open Android's native Cast / Wireless Display picker. */
    public void openCastSettings() {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    startActivity(new Intent(Settings.ACTION_CAST_SETTINGS));
                } catch (Exception e) {
                    try {
                        startActivity(new Intent(Settings.ACTION_SETTINGS));
                    } catch (Exception ignored) {
                    }
                }
            }
        });
    }

    /** Called from Rust via JNI for crisp tactile feedback on button taps. */
    @SuppressWarnings("deprecation")
    public void hapticTap() {
        try {
            Vibrator vib;
            if (Build.VERSION.SDK_INT >= 31) {
                VibratorManager vm = (VibratorManager) getSystemService(Context.VIBRATOR_MANAGER_SERVICE);
                vib = (vm != null) ? vm.getDefaultVibrator() : null;
            } else {
                vib = (Vibrator) getSystemService(Context.VIBRATOR_SERVICE);
            }
            if (vib == null || !vib.hasVibrator()) return;
            if (Build.VERSION.SDK_INT >= 29) {
                vib.vibrate(VibrationEffect.createPredefined(VibrationEffect.EFFECT_CLICK));
            } else if (Build.VERSION.SDK_INT >= 26) {
                vib.vibrate(VibrationEffect.createOneShot(18, VibrationEffect.DEFAULT_AMPLITUDE));
            } else {
                vib.vibrate(18);
            }
        } catch (Exception e) {
            Log.w(TAG, "hapticTap failed", e);
        }
    }

    /**
     * Called from Rust via JNI to query real system-bar + display-cutout insets in dp.
     * Packs (topDp << 32) | (bottomDp & 0xffffffffL), or 0 if window is not attached yet.
     */
    public long getSafeInsetsDp() {
        try {
            if (lastInsetsPacked != 0L) {
                return lastInsetsPacked;
            }
            Window w = getWindow();
            if (w == null) return 0L;
            View decor = w.getDecorView();
            if (decor == null) return 0L;
            long packed = packInsets(decor.getRootWindowInsets());
            if (packed != 0L) {
                lastInsetsPacked = packed;
            }
            return packed;
        } catch (Exception e) {
            Log.w(TAG, "Failed to query WindowInsets", e);
            return 0L;
        }
    }

    /** Called from Rust via JNI to open Android's native photo picker. */
    public void pickBackgroundImage() {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    Intent intent = new Intent(Intent.ACTION_GET_CONTENT);
                    intent.setType("image/*");
                    intent.addCategory(Intent.CATEGORY_OPENABLE);
                    startActivityForResult(Intent.createChooser(intent, "Choose background"), REQ_PICK_IMAGE);
                } catch (Exception e) {
                    Log.e(TAG, "Failed to launch photo picker", e);
                }
            }
        });
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode != REQ_PICK_IMAGE) {
            return;
        }
        if (resultCode != RESULT_OK || data == null) {
            photoPickerDone.set(true);
            return;
        }
        final Uri uri = data.getData();
        if (uri == null) {
            photoPickerDone.set(true);
            return;
        }
        new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    saveDownscaledBackground(uri);
                } finally {
                    photoPickerDone.set(true);
                }
            }
        }).start();
    }

    private void saveDownscaledBackground(Uri uri) {
        try {
            // Pass 1: inspect dimensions without allocating a full camera bitmap
            BitmapFactory.Options opts = new BitmapFactory.Options();
            opts.inJustDecodeBounds = true;
            try (InputStream is = getContentResolver().openInputStream(uri)) {
                if (is == null) return;
                BitmapFactory.decodeStream(is, null, opts);
            }
            int sample = 1;
            int w = opts.outWidth;
            int h = opts.outHeight;
            while ((w / sample) > MAX_DIM * 2 || (h / sample) > MAX_DIM * 2) {
                sample *= 2;
            }

            // Pass 2: decode subsampled bitmap
            BitmapFactory.Options decOpts = new BitmapFactory.Options();
            decOpts.inSampleSize = sample;
            Bitmap bmp;
            try (InputStream is = getContentResolver().openInputStream(uri)) {
                if (is == null) return;
                bmp = BitmapFactory.decodeStream(is, null, decOpts);
            }
            if (bmp == null) return;

            // Apply EXIF orientation (portrait camera photos) on API 24+
            bmp = applyExifRotation(uri, bmp);

            // Final exact clamp to MAX_DIM on long edge (matches mobile GLES texture cap)
            int bw = bmp.getWidth();
            int bh = bmp.getHeight();
            int maxSide = Math.max(bw, bh);
            if (maxSide > MAX_DIM) {
                float scale = (float) MAX_DIM / (float) maxSide;
                int nw = Math.max(1, Math.round(bw * scale));
                int nh = Math.max(1, Math.round(bh * scale));
                Bitmap scaled = Bitmap.createScaledBitmap(bmp, nw, nh, true);
                if (scaled != bmp) {
                    bmp.recycle();
                    bmp = scaled;
                }
            }

            File tmp = new File(getFilesDir(), "background.jpg.tmp");
            File dst = new File(getFilesDir(), "background.jpg");
            try (FileOutputStream fos = new FileOutputStream(tmp)) {
                bmp.compress(Bitmap.CompressFormat.JPEG, 88, fos);
                fos.getFD().sync();
            } finally {
                bmp.recycle();
            }
            if (!tmp.renameTo(dst)) {
                // Fallback if renameTo fails on overwrite
                if (dst.exists()) dst.delete();
                tmp.renameTo(dst);
            }
            Log.i(TAG, "Saved background image to " + dst.getAbsolutePath());
        } catch (Exception e) {
            Log.e(TAG, "Failed to save background image", e);
        }
    }

    private Bitmap applyExifRotation(Uri uri, Bitmap bmp) {
        if (Build.VERSION.SDK_INT < 24) {
            return bmp;
        }
        int degrees = 0;
        try (InputStream is = getContentResolver().openInputStream(uri)) {
            if (is == null) return bmp;
            ExifInterface exif = new ExifInterface(is);
            int orient = exif.getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL);
            if (orient == ExifInterface.ORIENTATION_ROTATE_90) degrees = 90;
            else if (orient == ExifInterface.ORIENTATION_ROTATE_180) degrees = 180;
            else if (orient == ExifInterface.ORIENTATION_ROTATE_270) degrees = 270;
        } catch (Exception ignored) {
            return bmp;
        }
        if (degrees == 0) return bmp;
        Matrix m = new Matrix();
        m.postRotate(degrees);
        Bitmap rotated = Bitmap.createBitmap(bmp, 0, 0, bmp.getWidth(), bmp.getHeight(), m, true);
        if (rotated != bmp) {
            bmp.recycle();
        }
        return rotated;
    }
}
