// Lumen's flat C interface over LibRaw. Keeping our own shim means the Rust side
// never depends on LibRaw's large internal struct layouts.
#include "libraw/libraw.h"

#include <cstring>
#include <ctime>
#include <new>

extern "C" {

enum { LUMEN_ERR_OOM = -1000, LUMEN_ERR_NO_PREVIEW = -1001 };
enum { LUMEN_IMG_JPEG = 1, LUMEN_IMG_BITMAP = 2 };

struct LumenRawInfo {
    char make[64];
    char model[64];
    char lens[128];
    float iso;
    float shutter;
    float aperture;
    float focal_len;
    long long timestamp;
    int width;
    int height;
    int raw_width;
    int raw_height;
    int flip;
    float cam_mul[4];
    float pre_mul[4];
};

struct LumenImage {
    int kind;
    int width;
    int height;
    int colors;
    int bits;
    const unsigned char *data;
    unsigned int data_size;
    void *opaque; // libraw_processed_image_t*, freed by lumen_raw_free_image
};

struct LumenDevelopOpts {
    int half_size;
    int linear;        // 1 = linear gamma, no auto-brightening (for our own pipeline)
    int output_color;  // LibRaw: 1 = sRGB, 4 = ProPhoto
    int demosaic;      // LibRaw user_qual, -1 = default
    int use_camera_wb;
};

const char *lumen_raw_version(void) { return LibRaw::version(); }

const char *lumen_raw_strerror(int code) {
    if (code == LUMEN_ERR_OOM) return "out of memory";
    if (code == LUMEN_ERR_NO_PREVIEW) return "no embedded preview";
    return libraw_strerror(code);
}

int lumen_raw_open_buffer(const unsigned char *buf, size_t len, void **out) {
    *out = nullptr;
    LibRaw *lr = new (std::nothrow) LibRaw(0);
    if (!lr) return LUMEN_ERR_OOM;
    int rc = lr->open_buffer(buf, len);
    if (rc != LIBRAW_SUCCESS) {
        delete lr;
        return rc;
    }
    *out = lr;
    return LIBRAW_SUCCESS;
}

// Opens from disk, reading only the parts LibRaw needs (metadata and previews
// stay cheap). On Windows `path` is a NUL-terminated UTF-16 string, else UTF-8.
int lumen_raw_open_path(const void *path, void **out) {
    *out = nullptr;
    LibRaw *lr = new (std::nothrow) LibRaw(0);
    if (!lr) return LUMEN_ERR_OOM;
#ifdef LIBRAW_WIN32_UNICODEPATHS
    int rc = lr->open_file(static_cast<const wchar_t *>(path));
#else
    int rc = lr->open_file(static_cast<const char *>(path));
#endif
    if (rc != LIBRAW_SUCCESS) {
        delete lr;
        return rc;
    }
    *out = lr;
    return LIBRAW_SUCCESS;
}

void lumen_raw_close(void *h) { delete static_cast<LibRaw *>(h); }

static void copy_str(char *dst, size_t cap, const char *src) {
    std::strncpy(dst, src, cap - 1);
    dst[cap - 1] = 0;
}

int lumen_raw_info(void *h, LumenRawInfo *out) {
    LibRaw *lr = static_cast<LibRaw *>(h);
    const libraw_data_t &d = lr->imgdata;
    std::memset(out, 0, sizeof(*out));
    copy_str(out->make, sizeof(out->make), d.idata.make);
    copy_str(out->model, sizeof(out->model), d.idata.model);
    copy_str(out->lens, sizeof(out->lens), d.lens.Lens);
    out->iso = d.other.iso_speed;
    out->shutter = d.other.shutter;
    out->aperture = d.other.aperture;
    out->focal_len = d.other.focal_len;
    out->timestamp = (long long)d.other.timestamp;
    out->width = d.sizes.width;
    out->height = d.sizes.height;
    out->raw_width = d.sizes.raw_width;
    out->raw_height = d.sizes.raw_height;
    out->flip = d.sizes.flip;
    for (int i = 0; i < 4; i++) out->cam_mul[i] = d.color.cam_mul[i];
    for (int i = 0; i < 4; i++) out->pre_mul[i] = d.color.pre_mul[i];
    return LIBRAW_SUCCESS;
}

// Extra metadata for export: artist, capture time as the camera wrote it ("YYYY:MM:DD
// HH:MM:SS", local time, empty if unknown) and GPS position (lat/lon in signed degrees, altitude
// in metres; has_gps = 0 when the file has none).
struct LumenRawMeta {
    char artist[64];
    char datetime[20];
    int has_gps;
    double lat;
    double lon;
    double alt;
};

int lumen_raw_meta(void *h, LumenRawMeta *out) {
    LibRaw *lr = static_cast<LibRaw *>(h);
    const libraw_data_t &d = lr->imgdata;
    std::memset(out, 0, sizeof(*out));
    copy_str(out->artist, sizeof(out->artist), d.other.artist);
    // LibRaw turned the EXIF date into a timestamp with mktime (local time); undo that.
    if (d.other.timestamp > 0) {
        time_t t = d.other.timestamp;
        struct tm lt;
#ifdef _WIN32
        bool ok = localtime_s(&lt, &t) == 0;
#else
        bool ok = localtime_r(&t, &lt) != nullptr;
#endif
        if (ok) std::strftime(out->datetime, sizeof(out->datetime), "%Y:%m:%d %H:%M:%S", &lt);
    }
    const libraw_gps_info_t &g = d.other.parsed_gps;
    if (g.gpsparsed) {
        double lat = g.latitude[0] + g.latitude[1] / 60.0 + g.latitude[2] / 3600.0;
        double lon = g.longitude[0] + g.longitude[1] / 60.0 + g.longitude[2] / 3600.0;
        if (lat != 0.0 || lon != 0.0) {
            out->has_gps = 1;
            out->lat = g.latref == 'S' ? -lat : lat;
            out->lon = g.longref == 'W' ? -lon : lon;
            out->alt = g.altref == 1 ? -g.altitude : g.altitude;
        }
    }
    return LIBRAW_SUCCESS;
}

// Autofocus data: Sony's focus location (w, h, x, y; 0s if none) and the first maker-note AF
// block (Canon AFInfo2/3), its tag and byte order ('II' or 'MM'). Returns the block length.
unsigned lumen_raw_af(void *h, unsigned short sony[4], const unsigned char **data, unsigned *tag, short *order) {
    LibRaw *lr = static_cast<LibRaw *>(h);
    const libraw_data_t &d = lr->imgdata;
    for (int i = 0; i < 4; i++) sony[i] = d.makernotes.sony.FocusLocation[i];
    *data = nullptr;
    *tag = 0;
    *order = 0;
    if (d.makernotes.common.afcount > 0 && d.makernotes.common.afdata[0].AFInfoData) {
        *data = d.makernotes.common.afdata[0].AFInfoData;
        *tag = d.makernotes.common.afdata[0].AFInfoData_tag;
        *order = d.makernotes.common.afdata[0].AFInfoData_order;
        return d.makernotes.common.afdata[0].AFInfoData_length;
    }
    return 0;
}

// Embedded previews LibRaw found: returns count, fills up to `cap` entries.
int lumen_raw_thumb_list(void *h, int *formats, int *widths, int *heights, unsigned *lengths, int cap) {
    LibRaw *lr = static_cast<LibRaw *>(h);
    const libraw_thumbnail_list_t &tl = lr->imgdata.thumbs_list;
    for (int i = 0; i < tl.thumbcount && i < cap; i++) {
        formats[i] = tl.thumblist[i].tformat;
        widths[i] = tl.thumblist[i].twidth;
        heights[i] = tl.thumblist[i].theight;
        lengths[i] = tl.thumblist[i].tlength;
    }
    return tl.thumbcount;
}

static void fill_image(libraw_processed_image_t *img, LumenImage *out) {
    out->kind = img->type == LIBRAW_IMAGE_JPEG ? LUMEN_IMG_JPEG : LUMEN_IMG_BITMAP;
    out->width = img->width;
    out->height = img->height;
    out->colors = img->colors;
    out->bits = img->bits;
    out->data = img->data;
    out->data_size = img->data_size;
    out->opaque = img;
}

// Extracts the largest embedded JPEG preview (full size on both the A7 IV and R10).
// Chosen by byte length: LibRaw reports 0x0 dimensions for the CR3 full-size JPEG.
int lumen_raw_preview(void *h, LumenImage *out) {
    LibRaw *lr = static_cast<LibRaw *>(h);
    std::memset(out, 0, sizeof(*out));
    const libraw_thumbnail_list_t &tl = lr->imgdata.thumbs_list;
    int best = -1;
    long long best_len = -1;
    for (int i = 0; i < tl.thumbcount; i++) {
        const libraw_thumbnail_item_t &t = tl.thumblist[i];
        if (t.tformat != LIBRAW_INTERNAL_THUMBNAIL_JPEG) continue;
        if ((long long)t.tlength > best_len) { best_len = t.tlength; best = i; }
    }
    int rc = best >= 0 ? lr->unpack_thumb_ex(best) : lr->unpack_thumb();
    if (rc != LIBRAW_SUCCESS) return rc;
    int err = 0;
    libraw_processed_image_t *img = lr->dcraw_make_mem_thumb(&err);
    if (!img) return err ? err : LUMEN_ERR_NO_PREVIEW;
    fill_image(img, out);
    return LIBRAW_SUCCESS;
}

// Extracts one specific embedded preview by its index in the thumbnail list.
int lumen_raw_preview_index(void *h, int index, LumenImage *out) {
    LibRaw *lr = static_cast<LibRaw *>(h);
    std::memset(out, 0, sizeof(*out));
    int rc = lr->unpack_thumb_ex(index);
    if (rc != LIBRAW_SUCCESS) return rc;
    int err = 0;
    libraw_processed_image_t *img = lr->dcraw_make_mem_thumb(&err);
    if (!img) return err ? err : LUMEN_ERR_NO_PREVIEW;
    fill_image(img, out);
    return LIBRAW_SUCCESS;
}

int lumen_raw_develop(void *h, const LumenDevelopOpts *o, LumenImage *out) {
    LibRaw *lr = static_cast<LibRaw *>(h);
    std::memset(out, 0, sizeof(*out));
    libraw_output_params_t &p = lr->imgdata.params;
    p.half_size = o->half_size;
    p.output_bps = 16;
    p.output_color = o->output_color;
    p.use_camera_wb = o->use_camera_wb;
    if (o->demosaic >= 0) p.user_qual = o->demosaic;
    if (o->linear) {
        p.gamm[0] = 1.0;
        p.gamm[1] = 1.0;
        p.no_auto_bright = 1;
    }
    int rc = lr->unpack();
    if (rc != LIBRAW_SUCCESS) return rc;
    rc = lr->dcraw_process();
    if (rc != LIBRAW_SUCCESS) return rc;
    int err = 0;
    libraw_processed_image_t *img = lr->dcraw_make_mem_image(&err);
    if (!img) return err ? err : LUMEN_ERR_OOM;
    fill_image(img, out);
    return LIBRAW_SUCCESS;
}

void lumen_raw_free_image(LumenImage *img) {
    if (img && img->opaque) {
        LibRaw::dcraw_clear_mem(static_cast<libraw_processed_image_t *>(img->opaque));
        img->opaque = nullptr;
        img->data = nullptr;
    }
}

// A local date and time ("as the camera wrote it") to a Unix time, the way LibRaw turns EXIF
// dates into timestamps (mktime), so JPEG/HEIC capture times match the RAW files'.
long long lumen_mktime_local(int y, int mo, int d, int h, int mi, int s) {
    struct tm t;
    std::memset(&t, 0, sizeof(t));
    t.tm_year = y - 1900;
    t.tm_mon = mo - 1;
    t.tm_mday = d;
    t.tm_hour = h;
    t.tm_min = mi;
    t.tm_sec = s;
    t.tm_isdst = -1;
    return (long long)mktime(&t);
}

} // extern "C"
