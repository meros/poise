// Shows HDR10 on a built-in panel step by step, for a panel that goes black in Poise but not under sway:
// docs/HARDWARE.md, "HDR".
//
//   hdr-panel-probe <card> <aux device or -> [connector, eDP-1] [seconds for each number, 4]
//
// It draws the numbers 1 to 6 on the panel, all in HDR10, from what sway does to what Poise does, and prints
// what the panel's registers hold. It needs root and a text console of its own: dev/hdr-control-run.sh runs it.
#include <drm_fourcc.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

static int fd, aux = -1;
static uint32_t conn, crtc, plane, slow, fast;
static drmModeModeInfo mode;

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
    else if (value) printf("   no property \"%s\"\n", name);
}

static uint64_t enum_value(const char *name, const char *entry) {
    uint64_t value = 0;
    drmModePropertyRes *p = drmModeGetProperty(fd, prop(conn, DRM_MODE_OBJECT_CONNECTOR, name, NULL));
    for (int i = 0; p && i < p->count_enums; i++)
        if (!strcmp(p->enums[i].name, entry)) value = p->enums[i].value;
    drmModeFreeProperty(p);
    return value;
}

static void reg(const char *what, unsigned at, int len) {
    uint8_t b[16];
    if (aux < 0) return;
    ssize_t n = pread(aux, b, len, at);
    printf("   %s 0x%03x:", what, at);
    if (n != len) printf(" %s", n < 0 ? strerror(errno) : "short read");
    for (int i = 0; i < n; i++) printf(" %02x", b[i]);
    printf("\n");
}

static uint32_t metadata(int poise) { // CTA-861, PQ. sway leaves all else at 0, "unknown"; Poise fills it in from the EDID.
    struct hdr_output_metadata m = {0};
    struct hdr_metadata_infoframe *i = &m.hdmi_metadata_type1;
    uint32_t id = 0;
    i->eotf = 2;
    if (poise) { // the Samsung ATNA40HQ02 of docs/HARDWARE.md
        static const uint16_t primaries[3][2] = {{34131, 15820}, {12256, 35693}, {6982, 2197}};
        for (int k = 0; k < 3; k++) i->display_primaries[k].x = primaries[k][0], i->display_primaries[k].y = primaries[k][1];
        i->white_point.x = 15625, i->white_point.y = 16455;
        i->max_display_mastering_luminance = i->max_cll = 993;
        i->min_display_mastering_luminance = 2;
        i->max_fall = 497;
    }
    if (drmModeCreatePropertyBlob(fd, &m, sizeof m, &id)) perror("metadata");
    return id;
}

static uint32_t picture(int number) {
    static const char *lit[] = {"", "bc", "abged", "abgcd", "fgbc", "afgcd", "afgedc", "abc"};
    uint32_t handle, pitch, fb = 0, w = mode.hdisplay, h = mode.vdisplay;
    uint64_t size, off;
    if (drmModeCreateDumbBuffer(fd, w, h, 32, 0, &handle, &pitch, &size) || drmModeMapDumbBuffer(fd, handle, &off)) {
        perror("buffer");
        exit(1);
    }
    uint8_t *px = mmap(0, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, off);
    if (px == MAP_FAILED) { perror("mmap"); exit(1); }
    uint32_t u = h / 12, x0 = w / 2 - 2 * u, x1 = w / 2 + 2 * u, y0 = 2 * u, ym = 6 * u, y1 = 10 * u, t = u / 2;
    // In PQ: figure about 200 nits, ground about 10. In SDR both are plain greys.
    uint32_t figure = 594u << 20 | 594u << 10 | 594u, ground = 300u << 20 | 300u << 10 | 300u;
    for (uint32_t y = 0; y < h; y++) {
        uint32_t *row = (uint32_t *)(px + (size_t)y * pitch);
        for (uint32_t x = 0; x < w; x++) {
            int in = x >= x0 && x < x1 && y >= y0 && y < y1, up = y < ym;
            char s = !in ? 0
                : y < y0 + t ? 'a' : y >= y1 - t ? 'd' : (y >= ym - t / 2 && y < ym + t / 2) ? 'g'
                : x < x0 + t ? (up ? 'f' : 'e') : x >= x1 - t ? (up ? 'b' : 'c') : 0;
            int side = in ? (x < x0 + t ? (up ? 'f' : 'e') : x >= x1 - t ? (up ? 'b' : 'c') : 0) : 0;
            row[x] = (s && strchr(lit[number], s)) || (side && strchr(lit[number], side)) ? figure : ground;
        }
    }
    munmap(px, size);
    uint32_t handles[4] = {handle}, pitches[4] = {pitch}, offsets[4] = {0};
    if (!drmModeAddFB2(fd, w, h, DRM_FORMAT_XRGB2101010, handles, pitches, offsets, &fb, 0)) return fb;
    printf("   no 10-bit buffers: 8 bits, with wrong colours\n"); // the virtual card, to try the program out
    if (drmModeAddFB2(fd, w, h, DRM_FORMAT_XRGB8888, handles, pitches, offsets, &fb, 0)) { perror("framebuffer"); exit(1); }
    return fb;
}

static void light(drmModeAtomicReq *req, uint32_t mode_blob, uint32_t fb) {
    const uint32_t R = DRM_MODE_OBJECT_CRTC, P = DRM_MODE_OBJECT_PLANE;
    set(req, conn, DRM_MODE_OBJECT_CONNECTOR, "CRTC_ID", crtc);
    set(req, crtc, R, "MODE_ID", mode_blob);
    set(req, crtc, R, "ACTIVE", 1);
    set(req, crtc, R, "VRR_ENABLED", 0);
    set(req, crtc, R, "DEGAMMA_LUT", 0);
    set(req, crtc, R, "CTM", 0);
    set(req, crtc, R, "GAMMA_LUT", 0);
    set(req, plane, P, "FB_ID", fb);
    set(req, plane, P, "CRTC_ID", crtc);
    set(req, plane, P, "SRC_X", 0);
    set(req, plane, P, "SRC_Y", 0);
    set(req, plane, P, "SRC_W", (uint64_t)mode.hdisplay << 16);
    set(req, plane, P, "SRC_H", (uint64_t)mode.vdisplay << 16);
    set(req, plane, P, "CRTC_X", 0);
    set(req, plane, P, "CRTC_Y", 0);
    set(req, plane, P, "CRTC_W", mode.hdisplay);
    set(req, plane, P, "CRTC_H", mode.vdisplay);
}

static void colour(drmModeAtomicReq *req, int hdr, int poise) {
    const uint32_t C = DRM_MODE_OBJECT_CONNECTOR;
    set(req, conn, C, "HDR_OUTPUT_METADATA", hdr ? metadata(poise) : 0);
    set(req, conn, C, "Colorspace", hdr ? enum_value("Colorspace", "BT2020_RGB") : 0);
    set(req, conn, C, "max bpc", 10);
}

static void commit(const char *what, drmModeAtomicReq *req) {
    int r = drmModeAtomicCommit(fd, req, DRM_MODE_ATOMIC_ALLOW_MODESET, NULL);
    drmModeAtomicFree(req);
    printf("   %s: %s\n", what, r ? strerror(-r) : "done");
}

static void dark(void) { // what smithay's clear() does
    drmModeAtomicReq *req = drmModeAtomicAlloc();
    set(req, conn, DRM_MODE_OBJECT_CONNECTOR, "CRTC_ID", 0);
    set(req, crtc, DRM_MODE_OBJECT_CRTC, "MODE_ID", 0);
    set(req, crtc, DRM_MODE_OBJECT_CRTC, "ACTIVE", 0);
    set(req, plane, DRM_MODE_OBJECT_PLANE, "FB_ID", 0);
    set(req, plane, DRM_MODE_OBJECT_PLANE, "CRTC_ID", 0);
    commit("dark", req);
}

static void identity_ramp(void) {
    drmModeCrtc *c = drmModeGetCrtc(fd, crtc);
    int n = c ? c->gamma_size : 0;
    drmModeFreeCrtc(c);
    if (n < 2) return;
    uint16_t *ramp = malloc(n * sizeof *ramp);
    for (int i = 0; ramp && i < n; i++) ramp[i] = (uint32_t)i * 65535 / (n - 1);
    int r = ramp ? drmModeCrtcSetGamma(fd, crtc, n, ramp, ramp, ramp) : -ENOMEM;
    printf("   gamma ramp of %d: %s\n", n, r ? strerror(errno) : "done");
    free(ramp);
}

static void readings(int seconds) {
    // 0x205 showed 05 all through a black picture under sway, and 01 through a good one.
    for (int i = 0; i < seconds; i++) {
        sleep(1);
        reg("sink", 0x205, 1);
    }
    reg("link", 0x202, 3);
    reg("vesa mode", 0x721, 1);
    reg("vesa target", 0x734, 3);
}

static void show(int number, const char *what, uint32_t mode_blob, int poise, int three, int ramp, int seconds) {
    printf("-- %d: %s\n", number, what);
    uint32_t fb = picture(number);
    drmModeAtomicReq *req = drmModeAtomicAlloc();
    if (three) {
        dark();
        colour(req, 1, poise);
        commit("connector", req);
        req = drmModeAtomicAlloc();
    } else {
        colour(req, 1, poise);
    }
    light(req, mode_blob, fb);
    commit("lit", req);
    if (ramp) identity_ramp();
    readings(seconds);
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
            drmModeModeInfo quick = mode = c->modes[0]; // the preferred one, as sway takes
            for (int m = 1; m < c->count_modes; m++)
                if (c->modes[m].hdisplay == mode.hdisplay && c->modes[m].vdisplay == mode.vdisplay && c->modes[m].vrefresh > quick.vrefresh)
                    quick = c->modes[m];
            drmModeCreatePropertyBlob(fd, &mode, sizeof mode, &slow);
            drmModeCreatePropertyBlob(fd, &quick, sizeof quick, &fast);
            printf("%ux%u at %u and %u Hz\n", mode.hdisplay, mode.vdisplay, mode.vrefresh, quick.vrefresh);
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
    int index = -1;
    for (int k = 0; res && k < res->count_crtcs; k++)
        if (res->crtcs[k] == crtc) index = k;
    drmModePlaneRes *planes = drmModeGetPlaneResources(fd);
    for (uint32_t i = 0; planes && index >= 0 && i < planes->count_planes; i++) {
        drmModePlane *p = drmModeGetPlane(fd, planes->planes[i]);
        uint64_t type = 0;
        if (!p) continue;
        prop(p->plane_id, DRM_MODE_OBJECT_PLANE, "type", &type);
        if (!plane && type == DRM_PLANE_TYPE_PRIMARY && p->possible_crtcs & (1u << index)) plane = p->plane_id;
        drmModeFreePlane(p);
    }
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc < 3) { fprintf(stderr, "usage: %s <card> <aux or -> [connector] [seconds]\n", argv[0]); return 2; }
    int seconds = argc > 4 ? atoi(argv[4]) : 4, held = -1;
    fd = open(argv[1], O_RDWR | O_CLOEXEC);
    if (fd < 0) { perror(argv[1]); return 1; }
    if (strcmp(argv[2], "-") && (aux = open(argv[2], O_RDWR | O_CLOEXEC)) < 0) { perror(argv[2]); return 1; }
    for (int i = 0; i < 25 && (held = drmSetMaster(fd)); i++) usleep(200000); // the compositor lets go first
    if (held) { perror("the card is in use"); return 1; }
    if (drmSetClientCap(fd, DRM_CLIENT_CAP_UNIVERSAL_PLANES, 1) || drmSetClientCap(fd, DRM_CLIENT_CAP_ATOMIC, 1)) { perror("atomic"); return 1; }
    find(argc > 3 ? argv[3] : "eDP-1");
    if (!conn || !crtc || !plane) { fprintf(stderr, "no such screen, or it has no CRTC\n"); return 1; }
    printf("connector %u, CRTC %u, plane %u\n", conn, crtc, plane);

    show(1, "as sway: 60 Hz, one commit, empty metadata", slow, 0, 0, 0, seconds);
    show(2, "120 Hz", fast, 0, 0, 0, seconds);
    show(3, "60 Hz, with Poise's metadata", slow, 1, 0, 0, seconds);
    show(4, "120 Hz, with Poise's metadata", fast, 1, 0, 0, seconds);
    show(5, "the same in Poise's three commits", fast, 1, 1, 0, seconds);
    show(6, "and Poise's gamma ramp", fast, 1, 1, 1, seconds);

    printf("-- back to SDR\n");
    drmModeAtomicReq *req = drmModeAtomicAlloc();
    colour(req, 0, 0);
    light(req, fast, picture(0));
    commit("SDR", req);
    return 0;
}
