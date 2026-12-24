package io.quocan3105.craft.cadcraft;

import android.app.Activity;
import android.content.ClipData;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.provider.OpenableColumns;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.view.Display;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.View;
import android.view.WindowManager;

import androidx.core.view.WindowCompat;
import androidx.core.view.WindowInsetsCompat;
import androidx.core.view.WindowInsetsControllerCompat;

import com.google.androidgamesdk.GameActivity;
import com.google.androidgamesdk.gametextinput.State;

import java.io.File;
import java.io.FileDescriptor;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.InterruptedIOException;
import java.nio.charset.StandardCharsets;
import java.util.Locale;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;

public class MainActivity extends GameActivity {
    private static final int REQ_OPEN_DOCUMENT = 9201;

    static {
        System.loadLibrary("cadcraft_android");
    }

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final ExecutorService ioPool = Executors.newSingleThreadExecutor();
    private boolean polling = false;

    private FileDescriptor pipe;
    private boolean penDown;
    /** The pen is on or just above the screen, or was a moment ago. */
    private boolean penNear;
    private boolean penButton;
    private boolean dropFingers;
    /** When the fingers on the screen first touched it; null with none. */
    private Long fingers;
    private boolean mouseTap;
    private float swipeX;
    private float swipeY;
    private String typed = "";

    private final Runnable pollPickTrigger = new Runnable() {
        @Override
        public void run() {
            if (!polling) return;
            File root = getFilesDir();
            if (root != null) {
                File flag = new File(root, ".pick_open");
                if (flag.exists() && flag.delete()) {
                    launchSafPicker();
                }
            }
            handler.postDelayed(this, 200);
        }
    };

    private void enableHighestRefreshRate() {
        try {
            Display display = getDisplay();
            if (display == null) return;
            Display.Mode current = display.getMode();
            Display.Mode best = current;
            for (Display.Mode m : display.getSupportedModes()) {
                if (m.getPhysicalWidth() == current.getPhysicalWidth()
                        && m.getPhysicalHeight() == current.getPhysicalHeight()
                        && m.getRefreshRate() > best.getRefreshRate()) {
                    best = m;
                }
            }
            if (best.getModeId() != current.getModeId()) {
                WindowManager.LayoutParams lp = getWindow().getAttributes();
                lp.preferredDisplayModeId = best.getModeId();
                getWindow().setAttributes(lp);
            }
        } catch (Throwable ignored) {}
    }

    private void applyTabletChrome() {
        getWindow().getAttributes().layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
        if (isInMultiWindowMode()) {
            WindowCompat.setDecorFitsSystemWindows(getWindow(), true);
            return;
        }
        WindowCompat.setDecorFitsSystemWindows(getWindow(), false);
        View decor = getWindow().getDecorView();
        WindowInsetsControllerCompat ctrl = new WindowInsetsControllerCompat(getWindow(), decor);
        ctrl.hide(WindowInsetsCompat.Type.systemBars());
        ctrl.setSystemBarsBehavior(WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
    }

    private void launchSafPicker() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
        startActivityForResult(intent, REQ_OPEN_DOCUMENT);
    }

    private void handleIncomingIntent(Intent intent) {
        if (intent == null) return;
        String action = intent.getAction();
        if (Intent.ACTION_VIEW.equals(action) && intent.getData() != null) {
            copyUriToInbox(intent.getData());
        } else if (Intent.ACTION_SEND.equals(action)) {
            Uri uri = intent.getParcelableExtra(Intent.EXTRA_STREAM);
            if (uri != null) copyUriToInbox(uri);
        }
    }

    private String queryDisplayName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, new String[]{OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                String n = c.getString(0);
                if (n != null && !n.trim().isEmpty()) return n.replace('/', '_').replace('\\', '_');
            }
        } catch (Throwable ignored) {}
        String last = uri.getLastPathSegment();
        if (last != null && !last.trim().isEmpty()) {
            int idx = last.lastIndexOf('/');
            return (idx >= 0 ? last.substring(idx + 1) : last).replace(':', '_');
        }
        return "drawing_" + System.currentTimeMillis() + ".dxf";
    }

    private void copyUriToInbox(final Uri uri) {
        ioPool.execute(() -> {
            File root = getFilesDir();
            if (root == null) root = getExternalFilesDir(null);
            if (root == null) return;
            File inbox = new File(root, "Inbox");
            if (!inbox.exists()) inbox.mkdirs();
            String name = queryDisplayName(uri);
            File tmp = new File(inbox, "." + name + ".tmp");
            File dst = new File(inbox, name);
            try (InputStream in = getContentResolver().openInputStream(uri);
                 FileOutputStream out = new FileOutputStream(tmp)) {
                if (in == null) return;
                byte[] buf = new byte[131072];
                int n;
                while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
                out.flush();
                tmp.renameTo(dst);
            } catch (Throwable ignored) {
                tmp.delete();
            }
        });
    }

    private void openPipe() {
        File fifo = new File(getFilesDir(), "input.fifo");
        try {
            if (!fifo.exists()) Os.mkfifo(fifo.getAbsolutePath(), OsConstants.S_IRUSR | OsConstants.S_IWUSR);
            // Read and write, so opening does not wait for the reader and the pipe outlives a reader that restarts.
            pipe = Os.open(fifo.getAbsolutePath(), OsConstants.O_RDWR | OsConstants.O_NONBLOCK, 0);
        } catch (ErrnoException e) {
            // Touch and the keyboard still reach the app through GameActivity.
            pipe = null;
        }
    }

    /**
     * winit runs one event loop per process and does not leave it when the activity goes, so a second activity in the
     * same process (after a move to a DeX display, say) would wait for it forever. The process ends with its activity
     * instead; the app's autosave files hold what was not saved.
     */
    @Override
    protected void onDestroy() {
        ioPool.shutdown();
        try {
            ioPool.awaitTermination(4, TimeUnit.SECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        Process.killProcess(Process.myPid());
        super.onDestroy();
    }

    // ---- input: text lines in a named pipe the Rust side reads (src/input.rs) ----

    /** Sends one line to the app; false when there is no pipe or it is full. */
    private boolean send(String line) {
        FileDescriptor fd = pipe;
        if (fd == null) return false;
        byte[] bytes = (line + "\n").getBytes(StandardCharsets.US_ASCII);
        try {
            return Os.write(fd, bytes, 0, bytes.length) == bytes.length;
        } catch (ErrnoException | InterruptedIOException e) {
            return false;
        }
    }

    /** GameActivity's one way into the app for touch, pen and mouse events, in the surface's own pixels. */
    @Override
    protected boolean processMotionEvent(MotionEvent event) {
        int tool = event.getToolType(0);
        if (tool == MotionEvent.TOOL_TYPE_STYLUS || tool == MotionEvent.TOOL_TYPE_ERASER) {
            return penEvent(event);
        }
        if (pipe != null && event.isFromSource(InputDevice.SOURCE_MOUSE)) {
            return mouseEvent(event);
        }
        // A palm that lands while the pen is on or just above the screen is no touch, for its whole contact.
        int action = event.getActionMasked();
        if (action == MotionEvent.ACTION_DOWN) dropFingers = penDown || penNear;
        if (dropFingers) return true;
        fingers = action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL ? null : event.getDownTime();
        return super.processMotionEvent(event);
    }

    private final Runnable pointerGone = () -> send("x");
    private final Runnable penLeft = () -> penNear = false;

    /** The pen has come: a hand already on the screen was resting there, so what it touches is taken back. */
    private void penCame(MotionEvent pen) {
        handler.removeCallbacks(penLeft);
        penNear = true;
        if (fingers == null) return;
        long now = pen.getEventTime();
        MotionEvent cancel = MotionEvent.obtain(fingers, now, MotionEvent.ACTION_CANCEL, 0, 0, 0);
        cancel.setSource(InputDevice.SOURCE_TOUCHSCREEN);
        fingers = null;
        dropFingers = true;
        super.processMotionEvent(cancel);
        cancel.recycle();
    }

    private boolean penEvent(MotionEvent event) {
        // Samsung reports a contact made with the S Pen's button held as actions 211 (down) to 214 (cancel).
        int action = event.getAction();
        boolean samsung = action >= 211 && action <= 214;
        MotionEvent pen = event;
        if (samsung) {
            pen = MotionEvent.obtain(event);
            pen.setAction(new int[] {MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP, MotionEvent.ACTION_MOVE, MotionEvent.ACTION_CANCEL}[action - 211]);
        }
        boolean button = samsung || (event.getButtonState() & (MotionEvent.BUTTON_STYLUS_PRIMARY | MotionEvent.BUTTON_SECONDARY)) != 0;
        if (button != penButton) {
            penButton = button;
            send(button ? "b 1" : "b 0");
        }
        switch (pen.getActionMasked()) {
            case MotionEvent.ACTION_HOVER_ENTER:
            case MotionEvent.ACTION_HOVER_MOVE:
                handler.removeCallbacks(pointerGone);
                penCame(pen);
                send("h " + pen.getX() + " " + pen.getY());
                return true;
            case MotionEvent.ACTION_HOVER_EXIT:
                // Sent before a contact as well as when the pen leaves: only a pen that does not land has left.
                handler.postDelayed(pointerGone, 80);
                handler.postDelayed(penLeft, 400);
                return true;
            case MotionEvent.ACTION_DOWN:
                handler.removeCallbacks(pointerGone);
                penCame(pen);
                penDown = true;
                // Every sample as the digitizer makes it, not one a frame.
                mSurfaceView.requestUnbufferedDispatch(pen);
                send("p");
                break;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:
                penDown = false;
                handler.removeCallbacks(penLeft);
                handler.postDelayed(penLeft, 400);
                send("u");
                break;
            default:
                break;
        }
        boolean handled = super.processMotionEvent(pen);
        if (samsung) pen.recycle();
        return handled;
    }

    private boolean mouseEvent(MotionEvent event) {
        float x = event.getX();
        float y = event.getY();
        int action = event.getActionMasked();
        int gesture = event.getClassification();
        if (gesture == MotionEvent.CLASSIFICATION_TWO_FINGER_SWIPE) {
            if (action == MotionEvent.ACTION_MOVE) send("s " + x + " " + y + " " + (x - swipeX) + " " + (y - swipeY));
            swipeX = x;
            swipeY = y;
            return true;
        }
        if (gesture == MotionEvent.CLASSIFICATION_PINCH) {
            if (action == MotionEvent.ACTION_MOVE) send("z " + event.getAxisValue(MotionEvent.AXIS_GESTURE_PINCH_SCALE_FACTOR));
            return true;
        }
        switch (action) {
            case MotionEvent.ACTION_SCROLL:
                send("w " + x + " " + y + " " + event.getAxisValue(MotionEvent.AXIS_HSCROLL)
                        + " " + event.getAxisValue(MotionEvent.AXIS_VSCROLL));
                return true;
            case MotionEvent.ACTION_HOVER_EXIT:
                handler.postDelayed(pointerGone, 80);
                return true;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:
                mouseTap = false;
                send("m " + x + " " + y + " 0");
                return true;
            case MotionEvent.ACTION_DOWN:
                // A tap on a touchpad can come without a button.
                mouseTap = event.getButtonState() == 0;
                break;
            default:
                break;
        }
        handler.removeCallbacks(pointerGone);
        send("m " + x + " " + y + " " + (mouseTap ? MotionEvent.BUTTON_PRIMARY : event.getButtonState()));
        return true;
    }

    /** What the input method finds before its cursor, so its Backspace has something to take from a field with text. */
    private static final String PADDING = " ".repeat(32);

    /**
     * Text from an input method (the on-screen keyboard, or Vietnamese typing on the cover keyboard), which winit ignores:
     * the difference from the last state, as deleted characters and new text.
     */
    @Override
    public void stateChanged(State state, boolean dismissed) {
        String now = state.text == null ? "" : state.text;
        if (dismissed) {
            typed = now;
            return;
        }
        int same = 0;
        while (same < typed.length() && same < now.length() && typed.charAt(same) == now.charAt(same)) same++;
        if (same > 0 && Character.isHighSurrogate(now.charAt(same - 1))) same--;
        int deleted = typed.codePointCount(same, typed.length());
        if (deleted > 0) send("d " + deleted);
        sendText(now.substring(same));
        typed = now;
        boolean composing = state.composingRegionStart >= 0 && state.composingRegionEnd > state.composingRegionStart;
        if (!composing && (now.length() < PADDING.length() / 2 || now.length() > 4000)) handler.post(padText);
    }

    private final Runnable padText = () -> {
        typed = PADDING;
        setTextInputState(new State(PADDING, PADDING.length(), PADDING.length(), -1, -1));
    };

    @Override
    public void onSoftwareKeyboardVisibilityChanged(boolean visible) {
        super.onSoftwareKeyboardVisibilityChanged(visible);
        send(visible ? "k 1" : "k 0");
        if (visible) handler.post(padText);
    }

    @Override
    public void onEditorAction(int action) {
        sendText("\n");
    }

    private void sendText(String text) {
        for (int i = 0; i < text.length(); ) {
            int end = Math.min(text.length(), i + 256);
            if (end < text.length() && Character.isHighSurrogate(text.charAt(end - 1))) end--;
            StringBuilder hex = new StringBuilder("t ");
            for (byte b : text.substring(i, end).getBytes(StandardCharsets.UTF_8)) hex.append(String.format(Locale.ROOT, "%02x", b & 0xff));
            send(hex.toString());
            i = end;
        }
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        applyTabletChrome();
        // Before the Rust thread starts, which opens it.
        openPipe();
        super.onCreate(savedInstanceState);
        enableHighestRefreshRate();
        handleIncomingIntent(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        handleIncomingIntent(intent);
    }

    @Override
    protected void onResume() {
        super.onResume();
        applyTabletChrome();
        enableHighestRefreshRate();
        polling = true;
        handler.postDelayed(pollPickTrigger, 200);
    }

    @Override
    protected void onPause() {
        polling = false;
        handler.removeCallbacks(pollPickTrigger);
        super.onPause();
    }

    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        if (level >= TRIM_MEMORY_RUNNING_LOW) {
            ioPool.execute(() -> {
                File root = getFilesDir();
                if (root != null) {
                    try (FileOutputStream out = new FileOutputStream(new File(root, ".trim_mem"))) {
                        out.write(String.valueOf(level).getBytes());
                    } catch (Throwable ignored) {}
                }
            });
        }
    }

    @Override
    @SuppressWarnings("deprecation")
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_OPEN_DOCUMENT && resultCode == Activity.RESULT_OK && data != null) {
            ClipData clip = data.getClipData();
            if (clip != null) {
                for (int i = 0; i < clip.getItemCount(); i++) {
                    Uri u = clip.getItemAt(i).getUri();
                    if (u != null) copyUriToInbox(u);
                }
            } else if (data.getData() != null) {
                copyUriToInbox(data.getData());
            }
        }
    }
}
