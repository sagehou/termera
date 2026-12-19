// SPDX-License-Identifier: GPL-3.0-only

package org.termera.app;

import android.app.NativeActivity;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import android.view.WindowManager;
import java.io.ByteArrayOutputStream;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.ArrayList;

public final class TermeraActivity extends NativeActivity {
    static {
        System.loadLibrary("termera_native");
    }

    private static final int PICK_FOLDER = 4001;
    private static final int PICKED = 0;
    private static final int CANCELLED = 1;
    private static final int UNAVAILABLE = 2;
    private static final int DENIED = 3;
    private static final int PAGE_SIZE = 128;
    private static final String[] COLUMNS = {
        Document.COLUMN_DOCUMENT_ID,
        Document.COLUMN_DISPLAY_NAME,
        Document.COLUMN_MIME_TYPE,
        Document.COLUMN_SIZE,
    };

    private long pendingPicker;

    private static native void nativeFolderPicked(long request, String treeUri, int status);

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
    }

    public void pickFolder(long request, String initialUri) {
        runOnUiThread(() -> {
            if (isFinishing() || isDestroyed()) {
                nativeFolderPicked(request, null, CANCELLED);
                return;
            }
            if (pendingPicker != 0) {
                nativeFolderPicked(request, null, UNAVAILABLE);
                return;
            }
            pendingPicker = request;
            Intent picker = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
            picker.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
            if (initialUri != null) {
                picker.putExtra(DocumentsContract.EXTRA_INITIAL_URI, Uri.parse(initialUri));
            }
            try {
                startActivityForResult(picker, PICK_FOLDER);
            } catch (ActivityNotFoundException | IllegalStateException error) {
                finishPicker(null, UNAVAILABLE);
            } catch (SecurityException error) {
                finishPicker(null, DENIED);
            }
        });
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode != PICK_FOLDER || pendingPicker == 0) {
            return;
        }
        if (resultCode != RESULT_OK || data == null) {
            finishPicker(null, CANCELLED);
            return;
        }
        Uri tree = data.getData();
        if (tree == null || !"content".equals(tree.getScheme()) || !DocumentsContract.isTreeUri(tree)) {
            finishPicker(null, UNAVAILABLE);
        } else if ((data.getFlags() & Intent.FLAG_GRANT_READ_URI_PERMISSION) == 0) {
            finishPicker(null, DENIED);
        } else {
            finishPicker(tree.toString(), PICKED);
        }
    }

    @Override
    protected void onDestroy() {
        finishPicker(null, CANCELLED);
        super.onDestroy();
    }

    private void finishPicker(String treeUri, int status) {
        long request = pendingPicker;
        pendingPicker = 0;
        if (request != 0) {
            nativeFolderPicked(request, treeUri, status);
        }
    }

    public String[] readFolderPage(String treeUri, String parentId, int offset,
            CancellationSignal cancel) throws FileNotFoundException {
        Uri tree = Uri.parse(treeUri);
        String parent = parentId != null ? parentId : DocumentsContract.getTreeDocumentId(tree);
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, parent);
        try (Cursor cursor = getContentResolver().query(children, COLUMNS, null, null, null, cancel)) {
            if (cursor == null) {
                throw new FileNotFoundException("Document provider did not open the folder");
            }
            int id = cursor.getColumnIndexOrThrow(Document.COLUMN_DOCUMENT_ID);
            int name = cursor.getColumnIndexOrThrow(Document.COLUMN_DISPLAY_NAME);
            int mime = cursor.getColumnIndexOrThrow(Document.COLUMN_MIME_TYPE);
            int size = cursor.getColumnIndex(Document.COLUMN_SIZE);
            ArrayList<String> page = new ArrayList<>(1 + PAGE_SIZE * COLUMNS.length);
            page.add("-1");
            int visited = 0;
            boolean current = cursor.moveToPosition(offset);
            while (current && visited < PAGE_SIZE) {
                cancel.throwIfCanceled();
                page.add(column(cursor, id));
                page.add(column(cursor, name));
                page.add(column(cursor, mime));
                page.add(column(cursor, size));
                visited++;
                current = cursor.moveToNext();
            }
            if (current) {
                page.set(0, Integer.toString(offset + visited));
            }
            return page.toArray(new String[0]);
        }
    }

    private static String column(Cursor cursor, int column) {
        return column < 0 || cursor.isNull(column) ? "" : cursor.getString(column);
    }

    public byte[] readDocument(String treeUri, String documentId, int limit, CancellationSignal cancel)
            throws IOException {
        Uri document = DocumentsContract.buildDocumentUriUsingTree(Uri.parse(treeUri), documentId);
        ParcelFileDescriptor descriptor = getContentResolver().openFileDescriptor(document, "r", cancel);
        if (descriptor == null) {
            throw new FileNotFoundException("Document provider did not open the file");
        }
        try (ParcelFileDescriptor.AutoCloseInputStream input =
                new ParcelFileDescriptor.AutoCloseInputStream(descriptor)) {
            ByteArrayOutputStream content = new ByteArrayOutputStream();
            byte[] buffer = new byte[8192];
            while (content.size() < limit) {
                cancel.throwIfCanceled();
                int count = input.read(buffer, 0, Math.min(buffer.length, limit - content.size()));
                if (count < 0) {
                    break;
                }
                if (count == 0) throw new IOException("Empty provider read");
                content.write(buffer, 0, count);
            }
            return content.toByteArray();
        }
    }

    // Only create new children. Never open a document selected by display name.
    public void saveDownload(String treeUri, String parentId, String name, byte[] data,
            CancellationSignal cancel) throws IOException {
        Uri tree = Uri.parse(treeUri);
        Uri parent = DocumentsContract.buildDocumentUriUsingTree(tree,
                parentId != null ? parentId : DocumentsContract.getTreeDocumentId(tree));
        cancel.throwIfCanceled();
        Uri created = DocumentsContract.createDocument(getContentResolver(), parent,
                "application/octet-stream", name);
        if (created == null) throw new IOException("Document creation failed");
        boolean complete = false;
        try {
            cancel.throwIfCanceled();
            ParcelFileDescriptor descriptor = getContentResolver().openFileDescriptor(created, "w", cancel);
            if (descriptor == null) throw new IOException("Document open failed");
            try (ParcelFileDescriptor.AutoCloseOutputStream out =
                    new ParcelFileDescriptor.AutoCloseOutputStream(descriptor)) {
                for (int offset = 0; offset < data.length; offset += 32768) {
                    cancel.throwIfCanceled();
                    out.write(data, offset, Math.min(32768, data.length - offset));
                }
                out.flush();
            }
            cancel.throwIfCanceled();
            complete = true;
        } finally {
            if (!complete) {
                try {
                    DocumentsContract.deleteDocument(getContentResolver(), created);
                } catch (IOException | RuntimeException ignored) {
                    // A disconnected provider can leave an incomplete new document.
                }
            }
        }
    }
}
