// Finds out whether a graphics card changes colours when a picture moves to an overlay plane:
// https://github.com/meros/poise/issues/300
//
//   overlay-colour-probe <card> <its folder in debugfs, or -> [connector, eDP-1] [seconds to look, 0]
//
// It draws one grey on the whole screen, and the same grey again with a part of it on an overlay plane, as
// Poise does with a video. The card's checksum of the finished picture (CRC, /sys/kernel/debug/dri/*/crtc-*/crc)
// tells whether the two are the same, without a camera. If they are not, it draws greys that are a little off
// until the checksums match, which gives the size of the change, inside and outside the overlay.
//
// With seconds to look it takes no checksums. It shows four parts of that length, with one to four white bars
// in the corner, and says at the end what each one was. Once a second a square in the middle may come and go:
//   a video on the overlay, the same picture without an overlay, a window on the overlay, and a video again
//   with the checksum running, which keeps the panel from refreshing itself (PSR).
// Whoever sits there says in which parts the square shows, without knowing which is which.
//
// It needs root for the checksum and the card to itself: dev/overlay-colour-run.sh runs it.
#include <drm_fourcc.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

// A third of white. In narrow range it is 16 + 219 / 3 = 89 exactly, so rounding is no excuse.
enum { GREY = 85, GREY_Y = 89 };
enum { BLOCK_W = 640, BLOCK_H = 480 };

static int fd;
static char crc_dir[300]; // empty: no checksums
static uint32_t conn, crtc, primary, overlay, mode_blob, gamma_blob;
static int crtc_index = -1;
static drmModeModeInfo mode;

typedef struct {
    uint32_t fb, w, h;
} Picture;

static uint32_t prop(uint32_t obj, uint32_t type, const char *name, uint64_t *value) {
    uint32_t id = 0;
    drmModeObjectProperties *all = drmModeObjectGetProperties(fd, obj, type);
    for (uint32_t i = 0; all && i < all->count_props && !id; i++) {
        drmModePropertyRes *p = drmModeGetProperty(fd, all->props[i]);
        if (p && !strcmp(p->name, name)) {
            id = p->prop_id;
            if (value) *value = all->prop_values[i];
        }
        drmModeFreeProperty(p);
    }
    drmModeFreeObjectProperties(all);
    return id;
}

static void set(drmModeAtomicReq *req, uint32_t obj, uint32_t type, const char *name, uint64_t value) {
    uint32_t id = prop(obj, type, name, NULL);
    if (id) drmModeAtomicAddProperty(req, obj, id, value);
}

static void set_enum(drmModeAtomicReq *req, uint32_t obj, const char *name, const char *entry) {
    uint32_t id = prop(obj, DRM_MODE_OBJECT_PLANE, name, NULL);
    drmModePropertyRes *p = id ? drmModeGetProperty(fd, id) : NULL;
    for (int i = 0; p && i < p->count_enums; i++)
        if (!strcmp(p->enums[i].name, entry)) drmModeAtomicAddProperty(req, obj, id, p->enums[i].value);
    drmModeFreeProperty(p);
}

static uint8_t *buffer(uint32_t w, uint32_t h, uint32_t bpp, uint32_t *handle, uint32_t *pitch) {
    uint64_t size, off;
    if (drmModeCreateDumbBuffer(fd, w, h, bpp, 0, handle, pitch, &size) || drmModeMapDumbBuffer(fd, *handle, &off)) {
        perror("buffer");
        exit(1);
    }
    uint8_t *px = mmap(0, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, off);
    if (px == MAP_FAILED) { perror("mmap"); exit(1); }
    return px;
}

// The framebuffer keeps the memory.
static void let_go(uint32_t handle) {
    drmModeDestroyDumbBuffer(fd, handle);
}

// The whole screen in one grey, with another one where the overlay goes.
static Picture screen(int around, int block) {
    Picture p = {0, mode.hdisplay, mode.vdisplay};
    uint32_t handle, pitch, x0 = (p.w - BLOCK_W) / 2 & ~1u, y0 = (p.h - BLOCK_H) / 2 & ~1u;
    uint8_t *px = buffer(p.w, p.h, 32, &handle, &pitch);
    for (uint32_t y = 0; y < p.h; y++)
        for (uint32_t x = 0; x < p.w; x++) {
            int in = x >= x0 && x < x0 + BLOCK_W && y >= y0 && y < y0 + BLOCK_H;
            ((uint32_t *)(px + (size_t)y * pitch))[x] = 0x010101u * (uint32_t)(in ? block : around);
        }
    if (drmModeAddFB(fd, p.w, p.h, 24, 32, pitch, handle, &p.fb)) { perror("framebuffer"); exit(1); }
    munmap(px, (size_t)pitch * p.h);
    let_go(handle);
    return p;
}

// The grey screen with `bars` white bars in the corner.
static Picture marked(int bars) {
    Picture p = {0, mode.hdisplay, mode.vdisplay};
    uint32_t handle, pitch;
    uint8_t *px = buffer(p.w, p.h, 32, &handle, &pitch);
    for (uint32_t y = 0; y < p.h; y++)
        for (uint32_t x = 0; x < p.w; x++) {
            int bar = y >= 40 && y < 140 && x >= 40 && x < 40 + 60u * (uint32_t)bars && (x - 40) % 60 < 30;
            ((uint32_t *)(px + (size_t)y * pitch))[x] = 0x010101u * (bar ? 200u : (uint32_t)GREY);
        }
    if (drmModeAddFB(fd, p.w, p.h, 24, 32, pitch, handle, &p.fb)) { perror("framebuffer"); exit(1); }
    munmap(px, (size_t)pitch * p.h);
    let_go(handle);
    return p;
}

static Picture rgb(int grey) {
    Picture p = {0, BLOCK_W, BLOCK_H};
    uint32_t handle, pitch;
    uint8_t *px = buffer(p.w, p.h, 32, &handle, &pitch);
    memset(px, grey, (size_t)pitch * p.h);
    if (drmModeAddFB(fd, p.w, p.h, 24, 32, pitch, handle, &p.fb)) perror("RGB framebuffer");
    munmap(px, (size_t)pitch * p.h);
    let_go(handle);
    return p;
}

static Picture nv12(int luma, uint32_t w, uint32_t h) {
    Picture p = {0, w, h};
    uint32_t handle, pitch, rows = (h + 63) & ~63u;
    uint8_t *px = buffer((w + 255) & ~255u, rows * 3 / 2, 8, &handle, &pitch);
    memset(px, luma, (size_t)pitch * rows);
    memset(px + (size_t)pitch * rows, 128, (size_t)pitch * rows / 2);
    uint32_t handles[4] = {handle, handle}, pitches[4] = {pitch, pitch}, offsets[4] = {0, pitch * rows};
    if (drmModeAddFB2(fd, w, h, DRM_FORMAT_NV12, handles, pitches, offsets, &p.fb, 0)) perror("NV12 framebuffer");
    munmap(px, (size_t)pitch * rows * 3 / 2);
    let_go(handle);
    return p;
}

static void plane(drmModeAtomicReq *req, uint32_t id, Picture p, int x, int y, uint32_t w, uint32_t h) {
    const uint32_t P = DRM_MODE_OBJECT_PLANE;
    set(req, id, P, "FB_ID", p.fb);
    set(req, id, P, "CRTC_ID", p.fb ? crtc : 0);
    set(req, id, P, "SRC_X", 0);
    set(req, id, P, "SRC_Y", 0);
    set(req, id, P, "SRC_W", (uint64_t)p.w << 16);
    set(req, id, P, "SRC_H", (uint64_t)p.h << 16);
    set(req, id, P, "CRTC_X", x);
    set(req, id, P, "CRTC_Y", y);
    set(req, id, P, "CRTC_W", w);
    set(req, id, P, "CRTC_H", h);
    set_enum(req, id, "COLOR_ENCODING", "ITU-R BT.709 YCbCr");
    set_enum(req, id, "COLOR_RANGE", "YCbCr limited range");
}

static int show(Picture below, Picture above, int modeset) {
    drmModeAtomicReq *req = drmModeAtomicAlloc();
    const uint32_t R = DRM_MODE_OBJECT_CRTC;
    if (modeset) {
        set(req, conn, DRM_MODE_OBJECT_CONNECTOR, "CRTC_ID", crtc);
        set(req, crtc, R, "MODE_ID", mode_blob);
        set(req, crtc, R, "ACTIVE", 1);
        set(req, crtc, R, "VRR_ENABLED", 0);
        set(req, crtc, R, "DEGAMMA_LUT", 0);
        set(req, crtc, R, "CTM", 0);
        set(req, crtc, R, "GAMMA_LUT", gamma_blob);
    }
    plane(req, primary, below, 0, 0, mode.hdisplay, mode.vdisplay);
    int x = (mode.hdisplay - BLOCK_W) / 2 & ~1, y = (mode.vdisplay - BLOCK_H) / 2 & ~1;
    if (above.fb) plane(req, overlay, above, x, y, BLOCK_W, BLOCK_H);
    else {
        set(req, overlay, DRM_MODE_OBJECT_PLANE, "FB_ID", 0);
        set(req, overlay, DRM_MODE_OBJECT_PLANE, "CRTC_ID", 0);
    }
    int r = drmModeAtomicCommit(fd, req, modeset ? DRM_MODE_ATOMIC_ALLOW_MODESET : 0, NULL);
    drmModeAtomicFree(req);
    return r;
}

// The checksum of what is on the screen. 0: none, or a picture that does not stand still.
static uint32_t checksum(void) {
    char path[512], line[256];
    if (!*crc_dir) return 0;
    snprintf(path, sizeof path, "%s/control", crc_dir);
    int control = open(path, O_WRONLY);
    if (control < 0 || write(control, "auto", 4) < 0) { perror(path); exit(1); }
    close(control);
    snprintf(path, sizeof path, "%s/data", crc_dir);
    int data = open(path, O_RDONLY | O_NONBLOCK);
    if (data < 0) { perror(path); exit(1); }
    uint32_t last = 0;
    int same = 0, n = 0, late = 0;
    // The first ones can be from before the change. A picture that stands still gives the same one each time.
    while (same < 4 && n < 60) {
        struct pollfd wait = {data, POLLIN, 0};
        if (poll(&wait, 1, 1000) <= 0) {
            if (++late < 5) continue; // a loaded computer
            printf("   no checksum came\n");
            return close(data), 0;
        }
        ssize_t len = read(data, line, sizeof line - 1);
        if (len <= 0) continue;
        line[len] = 0;
        // "<frame> <crc> ...": the frame may be XXXXXXXXXX.
        for (char *l = strtok(line, "\n"); l; l = strtok(NULL, "\n")) {
            uint32_t mix = 0;
            char *at = strchr(l, ' ');
            for (; at; at = strchr(at + 1, ' ')) mix = mix * 31 + (uint32_t)strtoul(at, NULL, 16);
            if (++n <= 5) continue;
            same = mix == last ? same + 1 : 0;
            last = mix;
        }
    }
    close(data);
    if (same < 4) printf("   the checksum of a still picture changes\n");
    return same < 4 ? 0 : last;
}

// Keeps the checksum on until the file is closed.
static int hold_checksum(void) {
    char path[512];
    if (!*crc_dir) return -1;
    snprintf(path, sizeof path, "%s/control", crc_dir);
    int control = open(path, O_WRONLY);
    if (control < 0 || write(control, "auto", 4) < 0) { perror(path); exit(1); }
    close(control);
    snprintf(path, sizeof path, "%s/data", crc_dir);
    int data = open(path, O_RDONLY | O_NONBLOCK);
    if (data < 0) perror(path);
    return data;
}

static Picture plain; // on the screen in between, so that a framebuffer never goes while it is shown

static void drop(Picture p) {
    Picture none = {0};
    show(plain, none, 0);
    drmModeRmFB(fd, p.fb);
}

static void compare(const char *what, int around, int block, Picture above) {
    Picture base = screen(around, block), none = {0};
    if (!above.fb) return;
    int r = show(base, none, 0);
    uint32_t drawn = r ? 0 : checksum();
    r = r ? r : show(base, above, 0);
    if (r) { printf("%s: refused (%s)\n", what, strerror(-r)); drop(base); return; }
    uint32_t layered = checksum();
    drop(base);
    if (!drawn || !layered) { printf("%s: no checksum\n", what); return; }
    printf("%s: %s (%08x %08x)\n", what, drawn == layered ? "the same picture" : "ANOTHER PICTURE", drawn, layered);
    if (drawn == layered) return;
    for (int far = 1; far <= 2; far++)
        for (int a = -far; a <= far; a++)
            for (int b = -far; b <= far; b++) {
                if (abs(a) != far && abs(b) != far) continue;
                if (around + a < 0 || block + b < 0) continue;
                Picture guess = screen(around + a, block + b);
                uint32_t is = show(guess, none, 0) ? 0 : checksum();
                drop(guess);
                if (is == layered) {
                    printf("   it is as if drawn with %+d of 255 around the overlay and %+d inside\n", a, b);
                    return;
                }
            }
    printf("   none of the greys up to 2 of 255 away gives it: a smaller or an uneven change\n");
}

static void find(const char *name) {
    drmModeRes *res = drmModeGetResources(fd);
    for (int i = 0; res && i < res->count_connectors && !conn; i++) {
        drmModeConnector *c = drmModeGetConnector(fd, res->connectors[i]);
        char is[64];
        if (!c) continue;
        snprintf(is, sizeof is, "%s-%u", drmModeGetConnectorTypeName(c->connector_type), c->connector_type_id);
        if (!strcmp(is, name) && c->count_modes) {
            conn = c->connector_id;
            mode = c->modes[0];
            drmModeCreatePropertyBlob(fd, &mode, sizeof mode, &mode_blob);
            uint32_t possible = 0;
            for (int e = 0; e < c->count_encoders; e++) {
                drmModeEncoder *enc = drmModeGetEncoder(fd, c->encoders[e]);
                if (!enc) continue;
                possible |= enc->possible_crtcs;
                if (enc->encoder_id == c->encoder_id) crtc = enc->crtc_id;
                drmModeFreeEncoder(enc);
            }
            for (int k = 0; k < res->count_crtcs && !crtc; k++)
                if (possible & (1u << k)) crtc = res->crtcs[k];
        }
        drmModeFreeConnector(c);
    }
    for (int k = 0; res && k < res->count_crtcs; k++)
        if (res->crtcs[k] == crtc) crtc_index = k;
    drmModePlaneRes *planes = drmModeGetPlaneResources(fd);
    for (uint32_t i = 0; planes && crtc_index >= 0 && i < planes->count_planes; i++) {
        drmModePlane *p = drmModeGetPlane(fd, planes->planes[i]);
        uint64_t type = 0;
        if (!p) continue;
        prop(p->plane_id, DRM_MODE_OBJECT_PLANE, "type", &type);
        if (p->possible_crtcs & (1u << crtc_index)) {
            if (type == DRM_PLANE_TYPE_PRIMARY && !primary) primary = p->plane_id;
            if (type == DRM_PLANE_TYPE_OVERLAY && !overlay) overlay = p->plane_id; // the one Poise takes first
        }
        drmModeFreePlane(p);
    }
}

// A table that changes nothing, as night light turned off leaves one.
static uint32_t straight_gamma(void) {
    uint64_t n = 0;
    uint32_t id = 0;
    prop(crtc, DRM_MODE_OBJECT_CRTC, "GAMMA_LUT_SIZE", &n);
    struct drm_color_lut *lut = n > 1 ? calloc(n, sizeof *lut) : NULL;
    for (uint64_t i = 0; lut && i < n; i++) lut[i].red = lut[i].green = lut[i].blue = i * 65535 / (n - 1);
    if (lut) drmModeCreatePropertyBlob(fd, lut, n * sizeof *lut, &id);
    free(lut);
    return id;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc < 3) { fprintf(stderr, "usage: %s <card> <debugfs folder or -> [connector] [seconds]\n", argv[0]); return 2; }
    int held = -1, look = argc > 4 ? atoi(argv[4]) : 0;
    fd = open(argv[1], O_RDWR | O_CLOEXEC);
    if (fd < 0) { perror(argv[1]); return 1; }
    for (int i = 0; i < 25 && (held = drmSetMaster(fd)); i++) usleep(200000); // the compositor lets go first
    if (held) { perror("the card is in use"); return 1; }
    if (drmSetClientCap(fd, DRM_CLIENT_CAP_UNIVERSAL_PLANES, 1) || drmSetClientCap(fd, DRM_CLIENT_CAP_ATOMIC, 1)) { perror("atomic"); return 1; }
    find(argc > 3 ? argv[3] : "eDP-1");
    if (!conn || !crtc || !primary || !overlay) { fprintf(stderr, "no such screen, or it has no overlay plane\n"); return 1; }
    printf("%ux%u at %u Hz, CRTC number %d\n", mode.hdisplay, mode.vdisplay, mode.vrefresh, crtc_index);

    if (strcmp(argv[2], "-")) snprintf(crc_dir, sizeof crc_dir, "%s/crtc-%d/crc", argv[2], crtc_index);

    Picture none = {0};
    plain = screen(GREY, GREY);
    int r = show(plain, none, 1);
    if (r) { printf("the screen does not light: %s\n", strerror(-r)); return 1; }

    Picture video = nv12(GREY_Y, BLOCK_W, BLOCK_H);
    for (int table = 0; *crc_dir && !look && table < 2; table++) {
        if (table && !(gamma_blob = straight_gamma())) break;
        if (table) show(plain, none, 1);
        printf("-- %s a gamma table\n", table ? "with" : "without");
        // The proof that the checksum sees a step of 1 in 255: this one has to say +0 and +1.
        compare("control, a window one step lighter", GREY, GREY, rgb(GREY + 1));
        compare("an RGB window", GREY, GREY, rgb(GREY));
        compare("a video", GREY, GREY, video);
        compare("a video at half its size, enlarged", GREY, GREY, nv12(GREY_Y, BLOCK_W / 2, BLOCK_H / 2));
        // Black stays black in nearly every way to calculate, so a change here is one around the video.
        compare("a black video on a grey screen", GREY, 0, nv12(16, BLOCK_W, BLOCK_H));
        compare("a white video on a grey screen", GREY, 255, nv12(235, BLOCK_W, BLOCK_H));
    }
    Picture window = rgb(GREY);
    const char *what[] = {"a video on the overlay", "no overlay", "an RGB window on the overlay",
                          "a video on the overlay, with the checksum on"};
    for (int part = 0; look && part < 4; part++) {
        // Two buffers of the same picture, so that a part without the overlay flips as the others do.
        Picture a = marked(part + 1), b = marked(part + 1), top[] = {video, none, window, video};
        int crc = part == 3 ? hold_checksum() : -1;
        show(a, none, 0);
        sleep(2);
        for (int i = 0; i < look && !r; i++) {
            r = i % 2 ? show(a, none, 0) : show(b, top[part], 0);
            sleep(1);
        }
        printf("%d: %s%s\n", part + 1, what[part], r ? ", refused" : "");
        if (crc >= 0) close(crc);
        r = 0;
        drop(a);
        drop(b);
    }
    return 0;
}
