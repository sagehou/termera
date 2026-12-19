// SPDX-License-Identifier: GPL-3.0-only

#include <ghostty/vt.h>
#include <stdlib.h>
#include <string.h>

#if GHOSTTY_VT_VERSION_MAJOR != 1 || GHOSTTY_VT_VERSION_MINOR != 0 || GHOSTTY_VT_VERSION_PATCH != 2
#error This bridge requires libghostty-vt 1.0.2 headers
#endif

typedef struct {
    GhosttyTerminal terminal;
    GhosttyRenderState render;
    GhosttyRenderStateRowIterator rows;
    GhosttyRenderStateRowCells cells;
    GhosttyRenderStateImageIterator images;
    GhosttySearch find;
} Vt;

typedef struct {
    uint16_t cols, rows, cursor_x, cursor_y;
    size_t history_rows;
    uint8_t alternate, cursor_visible, kitty_flags, at_prompt;
} VtState;

typedef struct {
    uint32_t codepoints[16];
    uint8_t count, width, truncated, bold;
    uint8_t foreground[3], background[3];
    uint8_t background_explicit;
} VtCell;

typedef struct {
    uint8_t *bytes;
    size_t capacity, length;
    bool overflow;
} Reply;

typedef struct {
    int32_t column, row, z;
    uint32_t layer, offset_x, offset_y, draw_width, draw_height;
    uint32_t source_x, source_y, source_width, source_height;
    uint32_t width, height, channels;
} VtImage;

typedef bool (*ImageVisitor)(void *, const VtImage *, const uint8_t *, size_t);

_Static_assert(sizeof(GhosttyResult) == sizeof(int32_t), "unexpected Ghostty result ABI");

#define TRY(call) do { GhosttyResult code = (call); if (code != GHOSTTY_SUCCESS) return code; } while (0)

bool termera_vt_abi_matches(size_t state, size_t cell, size_t reply_size, size_t image_size) {
    return strcmp(ghostty_version(), GHOSTTY_VT_VERSION) == 0 &&
        state == sizeof(VtState) && cell == sizeof(VtCell) && reply_size == sizeof(Reply) &&
        image_size == sizeof(VtImage);
}

void termera_vt_free(Vt *vt) {
    if (vt->find) ghostty_search_free(vt->find);
    ghostty_render_state_image_iterator_free(vt->images);
    ghostty_render_state_row_cells_free(vt->cells);
    ghostty_render_state_row_iterator_free(vt->rows);
    ghostty_render_state_free(vt->render);
    ghostty_terminal_free(vt->terminal);
    free(vt);
}

static void reply(GhosttyTerminal terminal, void *userdata, const uint8_t *bytes, size_t length) {
    (void)terminal;
    Reply *sink = userdata;
    if (!sink || !length || sink->overflow) return;
    if (length > sink->capacity - sink->length) {
        sink->overflow = true;
        return;
    }
    memcpy(sink->bytes + sink->length, bytes, length);
    sink->length += length;
}

static bool report_size(GhosttyTerminal term, void *userdata, GhosttySizeReportSize *size) {
    (void)userdata;
    uint32_t width, height;
    GhosttyTerminalData keys[] = {
        GHOSTTY_TERMINAL_DATA_COLS, GHOSTTY_TERMINAL_DATA_ROWS,
        GHOSTTY_TERMINAL_DATA_WIDTH_PX, GHOSTTY_TERMINAL_DATA_HEIGHT_PX,
    };
    void *outputs[] = { &size->columns, &size->rows, &width, &height };
    if (ghostty_terminal_get_multi(term, 4, keys, outputs, NULL) != GHOSTTY_SUCCESS ||
        !size->columns || !size->rows) return false;
    size->cell_width = width / size->columns;
    size->cell_height = height / size->rows;
    return true;
}

static GhosttyResult init(Vt *vt, size_t history_bytes, size_t history_lines) {
    const size_t apc_limit = 1024 * 1024;
    const size_t continuation_limit = 16 * 1024;
    const size_t clipboard_limit = 64 * 1024;
    const uint64_t image_limit = 2 * 1024 * 1024;
    const bool off = false;
    GhosttyTerminal term = vt->terminal;
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_WRITE_PTY, (const void *)reply));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_SIZE, (const void *)report_size));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &history_bytes));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &history_lines));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES, &apc_limit));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES_KITTY, &apc_limit));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE_MAX_BYTES, &clipboard_limit));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES, &continuation_limit));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT, &image_limit));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_FILE, &off));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE, NULL));
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM, &off));
    TRY(ghostty_render_state_new(NULL, &vt->render));
    TRY(ghostty_render_state_row_iterator_new(NULL, &vt->rows));
    TRY(ghostty_render_state_row_cells_new(NULL, &vt->cells));
    return ghostty_render_state_image_iterator_new(NULL, &vt->images);
}

static GhosttyResult wrap(GhosttyTerminal terminal, size_t history_bytes, size_t history_lines, Vt **out) {
    Vt *vt = calloc(1, sizeof(*vt));
    if (!vt) {
        ghostty_terminal_free(terminal);
        return GHOSTTY_OUT_OF_MEMORY;
    }
    vt->terminal = terminal;
    GhosttyResult code = init(vt, history_bytes, history_lines);
    if (code != GHOSTTY_SUCCESS) {
        termera_vt_free(vt);
        return code;
    }
    *out = vt;
    return GHOSTTY_SUCCESS;
}

GhosttyResult termera_vt_new(uint16_t cols, uint16_t rows, size_t bytes, size_t lines, Vt **out) {
    GhosttyTerminal terminal = NULL;
    TRY(ghostty_terminal_new(NULL, &terminal, cols, rows));
    return wrap(terminal, bytes, lines, out);
}

static GhosttyColorRgb rgb(const uint8_t *p) {
    return (GhosttyColorRgb){ .r = p[0], .g = p[1], .b = p[2] };
}

// Change only defaults. Leave OSC overrides and extended palette entries intact.
GhosttyResult termera_vt_colors(Vt *vt, const uint8_t *colors) {
    GhosttyColorRgb palette[256];
    GhosttyColorRgb foreground = rgb(colors), background = rgb(colors + 3), cursor = rgb(colors + 6);
    TRY(ghostty_terminal_get(vt->terminal, GHOSTTY_TERMINAL_DATA_COLOR_PALETTE_DEFAULT, &palette));
    for (size_t i = 0; i < 16; ++i) palette[i] = rgb(colors + 9 + i * 3);
    TRY(ghostty_terminal_set(vt->terminal, GHOSTTY_TERMINAL_OPT_COLOR_PALETTE, &palette));
    TRY(ghostty_terminal_set(vt->terminal, GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, &foreground));
    TRY(ghostty_terminal_set(vt->terminal, GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, &background));
    return ghostty_terminal_set(vt->terminal, GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, &cursor);
}

GhosttyResult termera_vt_write(Vt *vt, const uint8_t *bytes, size_t len, Reply *sink) {
    GhosttyTerminal term = vt->terminal;
    // VT effects are synchronous. The caller owns the buffer for this call.
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_USERDATA, sink));
    ghostty_terminal_vt_write(term, bytes, len);
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_USERDATA, NULL));
    bool processing_error = false;
    TRY(ghostty_terminal_get(term, GHOSTTY_TERMINAL_DATA_VT_PROCESSING_ERROR, &processing_error));
    return processing_error ? GHOSTTY_IO_ERROR : GHOSTTY_SUCCESS;
}

GhosttyResult termera_vt_resize(Vt *vt, uint16_t cols, uint16_t rows, uint32_t cell_width, uint32_t cell_height, Reply *sink) {
    GhosttyTerminal term = vt->terminal;
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_USERDATA, sink));
    GhosttyResult code = ghostty_terminal_resize(term, cols, rows, cell_width, cell_height);
    TRY(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_USERDATA, NULL));
    return code;
}

GhosttyResult termera_vt_state(const Vt *vt, VtState *state) {
    GhosttyTerminal term = vt->terminal;
    GhosttyTerminalScreen screen;
    bool visible, at_prompt;
    GhosttyTerminalData keys[] = {
        GHOSTTY_TERMINAL_DATA_COLS, GHOSTTY_TERMINAL_DATA_ROWS,
        GHOSTTY_TERMINAL_DATA_CURSOR_X, GHOSTTY_TERMINAL_DATA_CURSOR_Y,
        GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN,
        GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE, GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS,
        GHOSTTY_TERMINAL_DATA_CURSOR_AT_PROMPT,
    };
    void *outputs[] = {
        &state->cols, &state->rows, &state->cursor_x, &state->cursor_y, &state->history_rows,
        &screen, &visible, &state->kitty_flags, &at_prompt,
    };
    TRY(ghostty_terminal_get_multi(term, sizeof(keys) / sizeof(keys[0]), keys, outputs, NULL));
    state->alternate = screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE;
    state->cursor_visible = visible;
    state->at_prompt = at_prompt;
    return GHOSTTY_SUCCESS;
}

GhosttyResult termera_vt_dec_mode(const Vt *vt, uint16_t mode, bool *enabled) {
    GhosttyTerminalModeConfig query = { .mode = ghostty_mode_new(mode, false) };
    TRY(ghostty_terminal_get(vt->terminal, GHOSTTY_TERMINAL_DATA_MODE, &query));
    *enabled = query.value;
    return GHOSTTY_SUCCESS;
}

static GhosttyResult read_cell(GhosttyRenderStateRowCells curr, const GhosttyRenderStateColors *colors, VtCell *cell) {
    GhosttyCodepointBuffer text = { .ptr = cell->codepoints, .cap = 16 };
    GhosttyResult code = ghostty_render_state_row_cells_get(curr, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF, &text);
    if (code != GHOSTTY_SUCCESS && code != GHOSTTY_OUT_OF_SPACE) return code;
    cell->truncated = text.len > text.cap;
    cell->count = (uint8_t)(cell->truncated ? text.cap : text.len);

    GhosttyCell raw;
    GhosttyCellWide wide;
    GhosttyStyle style;
    TRY(ghostty_render_state_row_cells_get(curr, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW, &raw));
    TRY(ghostty_cell_get(raw, GHOSTTY_CELL_DATA_WIDE, &wide));
    TRY(ghostty_render_state_row_cells_get(curr, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE, &style));
    cell->width = wide == GHOSTTY_CELL_WIDE_WIDE ? 2 : wide == GHOSTTY_CELL_WIDE_NARROW ? 1 : 0;
    cell->bold = (style.flags & GHOSTTY_STYLE_FLAG_BOLD) != 0;

    GhosttyColorRgb foreground, background;
    code = ghostty_render_state_row_cells_get(curr, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR, &foreground);
    if (code == GHOSTTY_NO_VALUE) foreground = colors->foreground;
    else if (code != GHOSTTY_SUCCESS) return code;
    code = ghostty_render_state_row_cells_get(curr, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR, &background);
    if (code == GHOSTTY_NO_VALUE) background = colors->background;
    else if (code != GHOSTTY_SUCCESS) return code;
    cell->background_explicit = code == GHOSTTY_SUCCESS;
    if (style.flags & GHOSTTY_STYLE_FLAG_INVERSE) {
        GhosttyColorRgb swap = foreground;
        foreground = background;
        background = swap;
        cell->background_explicit = 1;
    }
    cell->foreground[0] = foreground.r;
    cell->foreground[1] = foreground.g;
    cell->foreground[2] = foreground.b;
    cell->background[0] = background.r;
    cell->background[1] = background.g;
    cell->background[2] = background.b;
    return GHOSTTY_SUCCESS;
}

// Screen owns the only incremental reader. Global changes invalidate every
// cached row. Individual rows can move, so a clean flag alone is insufficient.
GhosttyResult termera_vt_begin_rows(Vt *vt, bool *full) {
    TRY(ghostty_render_state_update(vt->render, vt->terminal));
    GhosttyRenderStateDirty dirty;
    TRY(ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_DIRTY, &dirty));
    *full = dirty == GHOSTTY_RENDER_STATE_DIRTY_FULL;
    dirty = GHOSTTY_RENDER_STATE_DIRTY_FALSE;
    TRY(ghostty_render_state_set(vt->render, GHOSTTY_RENDER_STATE_OPT_DIRTY, &dirty));
    return ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &vt->rows);
}

GhosttyResult termera_vt_next_row(Vt *vt, uint64_t id[2], bool *dirty) {
    if (!ghostty_render_state_row_iterator_next(vt->rows)) return GHOSTTY_INVALID_VALUE;
    GhosttyRenderStateRowId row_id;
    TRY(ghostty_render_state_row_get(vt->rows, GHOSTTY_RENDER_STATE_ROW_DATA_ID, &row_id));
    id[0] = row_id.bits[0];
    id[1] = row_id.bits[1];
    TRY(ghostty_render_state_row_get(vt->rows, GHOSTTY_RENDER_STATE_ROW_DATA_DIRTY, dirty));
    if (*dirty) {
        bool clean = false;
        TRY(ghostty_render_state_row_set(vt->rows, GHOSTTY_RENDER_STATE_ROW_OPT_DIRTY, &clean));
    }
    return GHOSTTY_SUCCESS;
}

GhosttyResult termera_vt_copy_row(Vt *vt, VtCell *output, size_t cols) {
    GhosttyRenderStateColors colors = GHOSTTY_INIT_SIZED(GhosttyRenderStateColors);
    TRY(ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_COLORS, &colors));
    TRY(ghostty_render_state_row_get(vt->rows, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &vt->cells));
    size_t x = 0;
    while (ghostty_render_state_row_cells_next(vt->cells)) {
        if (x == cols) return GHOSTTY_OUT_OF_SPACE;
        TRY(read_cell(vt->cells, &colors, &output[x++]));
    }
    return x == cols ? GHOSTTY_SUCCESS : GHOSTTY_INVALID_VALUE;
}

GhosttyResult termera_vt_frame(Vt *vt, VtCell *output, size_t capacity) {
    TRY(ghostty_render_state_update(vt->render, vt->terminal));
    TRY(ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &vt->rows));
    GhosttyRenderStateColors colors = GHOSTTY_INIT_SIZED(GhosttyRenderStateColors);
    TRY(ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_COLORS, &colors));
    size_t i = 0;
    while (ghostty_render_state_row_iterator_next(vt->rows)) {
        TRY(ghostty_render_state_row_get(vt->rows, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &vt->cells));
        while (ghostty_render_state_row_cells_next(vt->cells)) {
            if (i == capacity) return GHOSTTY_OUT_OF_SPACE;
            TRY(read_cell(vt->cells, &colors, &output[i++]));
        }
    }
    return i == capacity ? GHOSTTY_SUCCESS : GHOSTTY_INVALID_VALUE;
}

GhosttyResult termera_vt_viewport_cursor(Vt *vt, uint16_t *x, uint16_t *y, bool *visible) {
    TRY(ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_HAS_VALUE, visible));
    if (*visible) {
        TRY(ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_X, x));
        TRY(ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_Y, y));
    }
    return GHOSTTY_SUCCESS;
}

GhosttyResult termera_vt_scroll(Vt *vt, int32_t delta, uint8_t prompts) {
    GhosttyTerminalScrollViewport behavior = {0};
    if (prompts) {
        behavior.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA_PROMPT;
        behavior.value.delta_prompt = delta;
    } else {
        behavior.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA;
        behavior.value.delta = delta;
    }
    return ghostty_terminal_scroll_viewport(vt->terminal, behavior);
}

GhosttyResult termera_vt_pwd(const Vt *vt, uint8_t *bytes, size_t cap, size_t *len) {
    GhosttyString pwd;
    TRY(ghostty_terminal_get(vt->terminal, GHOSTTY_TERMINAL_DATA_PWD, &pwd));
    *len = pwd.len;
    if (pwd.len > cap) return GHOSTTY_OUT_OF_SPACE;
    if (pwd.len) memcpy(bytes, pwd.ptr, pwd.len);
    return GHOSTTY_SUCCESS;
}

GhosttyResult termera_vt_link(const Vt *vt, uint16_t x, uint16_t y, uint8_t *bytes, size_t cap, size_t *len) {
    GhosttyPoint point = { .tag = GHOSTTY_POINT_TAG_VIEWPORT, .value.coordinate = { .x = x, .y = y } };
    GhosttyGridRef grid = {0};
    TRY(ghostty_terminal_grid_ref(vt->terminal, point, &grid));
    GhosttyResult code = ghostty_grid_ref_hyperlink_uri(&grid, bytes, cap, len);
    if (code == GHOSTTY_NO_VALUE) {
        *len = 0;
        return GHOSTTY_SUCCESS;
    }
    return code;
}

GhosttyResult termera_vt_select_all(Vt *vt, uint8_t *bytes, size_t cap, size_t *len) {
    GhosttySelection selection = {0};
    GhosttyResult code = ghostty_terminal_select_all(vt->terminal, &selection);
    if (code == GHOSTTY_NO_VALUE) { *len = 0; return GHOSTTY_SUCCESS; }
    if (code != GHOSTTY_SUCCESS) return code;
    GhosttyFormatter fmt = NULL;
    const bool unwrap = true;
    TRY(ghostty_formatter_terminal_new(NULL, &fmt, vt->terminal));
    code = ghostty_formatter_set(fmt, GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrap);
    if (code == GHOSTTY_SUCCESS) code = ghostty_formatter_set(fmt, GHOSTTY_FORMATTER_OPT_SELECTION, &selection);
    if (code == GHOSTTY_SUCCESS) code = ghostty_formatter_format_buf(fmt, bytes, cap, len);
    ghostty_formatter_free(fmt);
    return code;
}

GhosttyResult termera_vt_search(Vt *vt, const uint8_t *bytes, size_t len, size_t *matches) {
    GhosttySearch search = NULL;
    TRY(ghostty_search_new(NULL, &search, vt->terminal));
    GhosttyString needle = { .ptr = bytes, .len = len };
    GhosttyResult code = ghostty_search_set(search, GHOSTTY_SEARCH_OPT_NEEDLE, &needle);
    if (code == GHOSTTY_SUCCESS) code = ghostty_search_run(search);
    if (code == GHOSTTY_SUCCESS) code = ghostty_search_get(search, GHOSTTY_SEARCH_DATA_TOTAL_MATCHES, matches);
    ghostty_search_free(search);
    return code;
}

GhosttyResult termera_vt_find_next(Vt *vt, const uint8_t *bytes, size_t len, size_t *matches, size_t *selected) {
    if (!vt->find) {
        TRY(ghostty_search_new(NULL, &vt->find, vt->terminal));
    }
    GhosttyString needle = { .ptr = bytes, .len = len };
    TRY(ghostty_search_set(vt->find, GHOSTTY_SEARCH_OPT_NEEDLE, &needle));
    GhosttyResult code = ghostty_search_select_next(vt->find);
    if (code == GHOSTTY_NO_VALUE) {
        *matches = 0;
        return GHOSTTY_SUCCESS;
    }
    if (code != GHOSTTY_SUCCESS) return code;
    TRY(ghostty_search_get(vt->find, GHOSTTY_SEARCH_DATA_TOTAL_MATCHES, matches));
    return ghostty_search_get(vt->find, GHOSTTY_SEARCH_DATA_SELECTED_INDEX, selected);
}

GhosttyResult termera_vt_snapshot(Vt *vt, uint8_t *bytes, size_t cap, size_t *len) {
    return ghostty_snapshot_encode_buf(vt->terminal, bytes, cap, len);
}

GhosttyResult termera_vt_restore(const uint8_t *bytes, size_t len, size_t history_bytes, size_t history_lines, Vt **out) {
    GhosttySnapshotDecoder decoder = NULL;
    GhosttyTerminal terminal = NULL;
    TRY(ghostty_snapshot_decoder_new_buf(NULL, &decoder, bytes, len));
    const size_t continuation_limit = 16 * 1024;
    GhosttyResult code = ghostty_snapshot_decoder_set(decoder, GHOSTTY_SNAPSHOT_DECODER_OPT_MAX_CONTINUATION_BYTES, &continuation_limit);
    if (code == GHOSTTY_SUCCESS) code = ghostty_snapshot_decoder_decode(decoder, &terminal);
    ghostty_snapshot_decoder_free(decoder);
    if (code != GHOSTTY_SUCCESS) return code;
    return wrap(terminal, history_bytes, history_lines, out);
}

GhosttyResult termera_vt_image_count(Vt *vt, size_t *count) {
    TRY(ghostty_render_state_update(vt->render, vt->terminal));
    TRY(ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR, &vt->images));
    *count = 0;
    while (ghostty_render_state_image_iterator_next(vt->images)) ++*count;
    return GHOSTTY_SUCCESS;
}

GhosttyResult termera_vt_visit_images(Vt *vt, ImageVisitor visit, void *context) {
    // Use the same render state last captured by termera_vt_frame.
    TRY(ghostty_render_state_get(vt->render, GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR, &vt->images));
    GhosttyKittyGraphics graphics = NULL;

    for (size_t visited = 0; visited < 128 && ghostty_render_state_image_iterator_next(vt->images); ++visited) {
        VtImage placement = {0};
        GhosttyImageProtocol protocol;
        GhosttyImageLayer layer;
        uint32_t id;
        const GhosttyRenderStateImageData keys[] = {
            GHOSTTY_RENDER_STATE_IMAGE_DATA_PROTOCOL, GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER, GHOSTTY_RENDER_STATE_IMAGE_DATA_Z,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_COL, GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_ROW,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_X, GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_Y,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_WIDTH, GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_HEIGHT,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_X, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_Y,
            GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_WIDTH, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_HEIGHT,
        };
        void *values[] = {
            &protocol, &id, &layer, &placement.z, &placement.column, &placement.row,
            &placement.offset_x, &placement.offset_y, &placement.draw_width, &placement.draw_height,
            &placement.source_x, &placement.source_y, &placement.source_width, &placement.source_height,
        };
        TRY(ghostty_render_state_image_get_multi(vt->images, sizeof(keys) / sizeof(keys[0]), keys, values, NULL));
        if (protocol != GHOSTTY_IMAGE_PROTOCOL_KITTY || layer > GHOSTTY_IMAGE_LAYER_ABOVE_TEXT) continue;
        placement.layer = (uint32_t)layer;

        if (!graphics) {
            TRY(ghostty_terminal_get(vt->terminal, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, &graphics));
        }
        GhosttyKittyGraphicsImage image = ghostty_kitty_graphics_image(graphics, id);
        if (!image) continue;
        GhosttyString pixels;
        GhosttyKittyImageFormat format;
        const GhosttyKittyGraphicsImageData image_keys[] = {
            GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH,
            GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS,
        };
        void *image_values[] = { &format, &placement.width, &placement.height, &pixels };
        GhosttyResult code = ghostty_kitty_graphics_image_get_multi(image, 4, image_keys, image_values, NULL);
        if (code == GHOSTTY_NO_VALUE) continue;
        if (code != GHOSTTY_SUCCESS) return code;
        if (format == GHOSTTY_KITTY_IMAGE_FORMAT_RGB) placement.channels = 3;
        else if (format == GHOSTTY_KITTY_IMAGE_FORMAT_RGBA) placement.channels = 4;
        else continue;
        if (!visit(context, &placement, pixels.ptr, pixels.len)) break;
    }
    return GHOSTTY_SUCCESS;
}

GhosttyResult termera_vt_memory(const Vt *vt, uint64_t *grid, uint64_t *images) {
    GhosttyTerminalMemoryUsage memory = GHOSTTY_INIT_SIZED(GhosttyTerminalMemoryUsage);
    TRY(ghostty_terminal_get(vt->terminal, GHOSTTY_TERMINAL_DATA_MEMORY_USAGE, &memory));
    *grid = memory.primary_resident_bytes + memory.alternate_resident_bytes;
    *images = memory.primary_image_bytes + memory.alternate_image_bytes;
    return GHOSTTY_SUCCESS;
}

GhosttyResult termera_vt_key(Vt *vt, uint8_t key, uint8_t letter, bool control, bool alt,
                            uint8_t *bytes, size_t cap, size_t *len) {
    GhosttyKeyEncoder encoder = NULL;
    GhosttyKeyEvent event = NULL;
    const GhosttyKey keys[] = {
        GHOSTTY_KEY_ARROW_UP, GHOSTTY_KEY_ENTER, GHOSTTY_KEY_ESCAPE, GHOSTTY_KEY_BACKSPACE,
        GHOSTTY_KEY_ARROW_DOWN, GHOSTTY_KEY_ARROW_LEFT, GHOSTTY_KEY_ARROW_RIGHT,
        GHOSTTY_KEY_HOME, GHOSTTY_KEY_END, GHOSTTY_KEY_PAGE_UP, GHOSTTY_KEY_PAGE_DOWN,
        GHOSTTY_KEY_INSERT, GHOSTTY_KEY_DELETE, GHOSTTY_KEY_TAB,
        GHOSTTY_KEY_F1, GHOSTTY_KEY_F2, GHOSTTY_KEY_F3, GHOSTTY_KEY_F4,
        GHOSTTY_KEY_F5, GHOSTTY_KEY_F6, GHOSTTY_KEY_F7, GHOSTTY_KEY_F8,
        GHOSTTY_KEY_F9, GHOSTTY_KEY_F10, GHOSTTY_KEY_F11, GHOSTTY_KEY_F12,
    };
    if (!letter && key >= sizeof(keys) / sizeof(keys[0])) return GHOSTTY_INVALID_VALUE;
    if (letter && (letter < 'a' || letter > 'z')) return GHOSTTY_INVALID_VALUE;
    GhosttyKey physical = letter ? (GhosttyKey)(GHOSTTY_KEY_A + letter - 'a') : keys[key];
    GhosttyMods mods = (control ? GHOSTTY_MODS_CTRL : 0) | (alt ? GHOSTTY_MODS_ALT : 0);
    TRY(ghostty_key_encoder_new(NULL, &encoder));
    GhosttyResult code = ghostty_key_event_new(NULL, &event);
    if (code == GHOSTTY_SUCCESS) code = ghostty_key_encoder_set_from_terminal(encoder, vt->terminal);
    if (code == GHOSTTY_SUCCESS) code = ghostty_key_event_set_action(event, GHOSTTY_KEY_ACTION_PRESS);
    if (code == GHOSTTY_SUCCESS) code = ghostty_key_event_set_key(event, physical);
    if (code == GHOSTTY_SUCCESS) code = ghostty_key_event_set_mods(event, mods);
    if (code == GHOSTTY_SUCCESS && letter) {
        code = ghostty_key_event_set_unshifted_codepoint(event, letter);
        if (code == GHOSTTY_SUCCESS) {
            GhosttyString utf8 = { .ptr = &letter, .len = 1 };
            code = ghostty_key_event_set_utf8(event, utf8);
        }
    }
    if (code == GHOSTTY_SUCCESS) code = ghostty_key_encoder_encode(encoder, event, bytes, cap, len);
    ghostty_key_event_free(event);
    ghostty_key_encoder_free(encoder);
    return code;
}

GhosttyResult termera_vt_mouse_button(Vt *vt, VtState state, uint32_t cell_width, uint32_t cell_height,
                                    float x, float y, uint8_t button, bool pressed, uint16_t mods,
                                    uint8_t *bytes, size_t cap, size_t *len) {
    GhosttyMouseEncoder encoder = NULL;
    GhosttyMouseEvent event = NULL;
    GhosttyMouseEncoderSize size = GHOSTTY_INIT_SIZED(GhosttyMouseEncoderSize);
    size.cell_width = cell_width;
    size.cell_height = cell_height;
    size.screen_width = state.cols * cell_width;
    size.screen_height = state.rows * cell_height;
    TRY(ghostty_mouse_encoder_new(NULL, &encoder));
    GhosttyResult code = ghostty_mouse_event_new(NULL, &event);
    if (code == GHOSTTY_SUCCESS) code = ghostty_mouse_encoder_set_from_terminal(encoder, vt->terminal);
    if (code == GHOSTTY_SUCCESS) code = ghostty_mouse_encoder_set(encoder, GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size);
    if (code == GHOSTTY_SUCCESS) code = ghostty_mouse_event_set_action(event,
        pressed ? GHOSTTY_MOUSE_ACTION_PRESS : GHOSTTY_MOUSE_ACTION_RELEASE);
    if (code == GHOSTTY_SUCCESS) code = ghostty_mouse_event_set_button(event, (GhosttyMouseButton)button);
    if (code == GHOSTTY_SUCCESS) code = ghostty_mouse_event_set_mods(event, mods);
    if (code == GHOSTTY_SUCCESS) code = ghostty_mouse_event_set_position(event, (GhosttyMousePosition){ .x = x, .y = y });
    if (code == GHOSTTY_SUCCESS) code = ghostty_mouse_encoder_encode(encoder, event, bytes, cap, len);
    ghostty_mouse_event_free(event);
    ghostty_mouse_encoder_free(encoder);
    return code;
}

GhosttyResult termera_vt_focus(bool gained, uint8_t *bytes, size_t cap, size_t *len) {
    return ghostty_focus_encode(gained ? GHOSTTY_FOCUS_GAINED : GHOSTTY_FOCUS_LOST, bytes, cap, len);
}

GhosttyResult termera_vt_paste(char *text, size_t text_len, bool bracketed, uint8_t *out, size_t cap, size_t *len) {
    if (!ghostty_paste_is_safe(text, text_len)) return GHOSTTY_REJECTED;
    return ghostty_paste_encode(text, text_len, bracketed, out, cap, len);
}
