/*
 * The licence and feature gate for the bundled libmpv and FFmpeg.
 *
 *   lgpl-gate <work-dir>
 *
 * Built by check-lgpl-bundle.sh against the bundle's own lib/ (never the
 * build prefix) and run from beside it, so every library it touches is the
 * one that ships. It fails (exit 1) when:
 *   - any FFmpeg library reports a licence other than LGPL 2.1 or later, or
 *     a build configuration with --enable-gpl, --enable-version3 or
 *     --enable-nonfree;
 *   - something HypoDJ needs is missing: the pcm_s16le and pcm_f32le
 *     encoders, the wav muxer, the volume, astats, asetnsamples and aresample
 *     filters, the common audio decoders and demuxers, the file, http and
 *     https protocols;
 *   - libmpv's own build record ("List of enabled features", logged at
 *     verbose level by mpv_initialize) names gpl or (on macOS) lacks
 *     coreaudio, or its configuration lacks -Dgpl=false;
 *   - a short encode to WAV (o=, of=wav, oac=pcm_s16le, as HypoDJ's file
 *     output does) of a generated one-second tone writes no PCM;
 *   - the labelled astats viz node (af=@viz:astats=metadata=1:reset=1, as
 *     HypoDJ's level meter uses it) never reports lavfi.astats.Overall.RMS_level.
 * No sound reaches a device: the encode writes a file, the viz run uses ao=null.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>

#include <libavcodec/avcodec.h>
#include <libavfilter/avfilter.h>
#include <libavformat/avformat.h>
#include <libavutil/avutil.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>
#include <mpv/client.h>

static int failures;

static void fail(const char *what, const char *detail)
{
    printf("FAIL: %s%s%s\n", what, detail ? ": " : "", detail ? detail : "");
    failures++;
}

static void library(const char *name, const char *licence, const char *conf)
{
    printf("%s licence: %s\n%s configuration: %s\n", name, licence, name, conf);
    if (strncmp(licence, "LGPL version 2.1 or later", 25) != 0)
        fail(name, "licence is not LGPL version 2.1 or later");
    const char *bad[] = {"--enable-gpl", "--enable-version3", "--enable-nonfree"};
    for (size_t i = 0; i < sizeof bad / sizeof *bad; i++) {
        const char *p = conf;
        size_t n = strlen(bad[i]);
        while ((p = strstr(p, bad[i]))) {
            if (p[n] == '\0' || p[n] == ' ') {
                fail(name, bad[i]);
                break;
            }
            p += n;
        }
    }
}

static void need(int ok, const char *kind, const char *name)
{
    printf("%s %s: %s\n", kind, name, ok ? "present" : "MISSING");
    if (!ok)
        fail(kind, name);
}

static void write_tone(const char *path)
{
    const uint32_t rate = 44100, frames = rate, channels = 2, bytes = frames * channels * 2;
    FILE *f = fopen(path, "wb");
    if (!f) {
        fail("cannot write", path);
        exit(1);
    }
    uint8_t h[44] = "RIFF....WAVEfmt ";
    uint32_t v;
    v = 36 + bytes; memcpy(h + 4, &v, 4);
    v = 16; memcpy(h + 16, &v, 4);
    uint16_t s = 1; memcpy(h + 20, &s, 2);
    s = (uint16_t)channels; memcpy(h + 22, &s, 2);
    memcpy(h + 24, &rate, 4);
    v = rate * channels * 2; memcpy(h + 28, &v, 4);
    s = (uint16_t)(channels * 2); memcpy(h + 32, &s, 2);
    s = 16; memcpy(h + 34, &s, 2);
    memcpy(h + 36, "data", 4);
    memcpy(h + 40, &bytes, 4);
    fwrite(h, 1, 44, f);
    for (uint32_t i = 0; i < frames; i++) {
        /* A 441 Hz triangle wave: 100 samples a period, no libm needed. */
        int phase = (int)(i % 100);
        int16_t x = (int16_t)((phase < 50 ? phase * 2 - 50 : 150 - phase * 2) * 300);
        fwrite(&x, 2, 1, f);
        fwrite(&x, 2, 1, f);
    }
    fclose(f);
}

static mpv_handle *mpv_new(const char *log_file)
{
    mpv_handle *h = mpv_create();
    if (!h) {
        fail("mpv_create", NULL);
        exit(1);
    }
    mpv_set_option_string(h, "vid", "no");
    mpv_set_option_string(h, "video", "no");
    mpv_set_option_string(h, "terminal", "no");
    mpv_set_option_string(h, "config", "no");
    if (log_file)
        mpv_set_option_string(h, "log-file", log_file);
    return h;
}

/* Waits for the end of the loaded file; returns its end reason or -1. */
static int wait_end(mpv_handle *h, double timeout, int (*on_change)(mpv_event_property *))
{
    for (double waited = 0; waited < timeout; waited += 0.25) {
        mpv_event *e = mpv_wait_event(h, 0.25);
        if (e->event_id == MPV_EVENT_PROPERTY_CHANGE && on_change &&
            on_change((mpv_event_property *)e->data))
            return 0;
        if (e->event_id == MPV_EVENT_END_FILE) {
            mpv_event_end_file *ef = e->data;
            return ef->reason == MPV_END_FILE_REASON_ERROR ? -ef->error - 1000 : (int)ef->reason;
        }
    }
    return -1;
}

static int viz_seen;

static int viz_change(mpv_event_property *p)
{
    if (p->format != MPV_FORMAT_NODE || strcmp(p->name, "af-metadata/viz") != 0)
        return 0;
    mpv_node *n = p->data;
    if (n->format != MPV_FORMAT_NODE_MAP)
        return 0;
    for (int i = 0; i < n->u.list->num; i++) {
        if (strcmp(n->u.list->keys[i], "lavfi.astats.Overall.RMS_level") == 0 &&
            n->u.list->values[i].format == MPV_FORMAT_STRING) {
            printf("astats viz node: lavfi.astats.Overall.RMS_level = %s\n",
                   n->u.list->values[i].u.string);
            viz_seen = 1;
            return 1;
        }
    }
    return 0;
}

static char *slurp(const char *path)
{
    FILE *f = fopen(path, "rb");
    if (!f)
        return NULL;
    fseek(f, 0, SEEK_END);
    long n = ftell(f);
    fseek(f, 0, SEEK_SET);
    char *buf = calloc(1, (size_t)n + 1);
    if (buf && fread(buf, 1, (size_t)n, f) != (size_t)n) {
        free(buf);
        buf = NULL;
    }
    fclose(f);
    return buf;
}

static int has_word(const char *line, const char *word)
{
    size_t n = strlen(word);
    for (const char *p = line; (p = strstr(p, word)); p += n) {
        int before = p == line || p[-1] == ' ';
        int after = p[n] == ' ' || p[n] == '\n' || p[n] == '\0';
        if (before && after)
            return 1;
    }
    return 0;
}

int main(int argc, char **argv)
{
    if (argc != 2) {
        fprintf(stderr, "usage: lgpl-gate <work-dir>\n");
        return 2;
    }
    char tone[4096], out[4096], log[4096];
    snprintf(tone, sizeof tone, "%s/tone.wav", argv[1]);
    snprintf(out, sizeof out, "%s/encoded.wav", argv[1]);
    snprintf(log, sizeof log, "%s/mpv.log", argv[1]);

    /* FFmpeg: licence and build configuration, from each library itself. */
    library("libavutil", avutil_license(), avutil_configuration());
    library("libavcodec", avcodec_license(), avcodec_configuration());
    library("libavformat", avformat_license(), avformat_configuration());
    library("libavfilter", avfilter_license(), avfilter_configuration());
    library("libswresample", swresample_license(), swresample_configuration());
    library("libswscale", swscale_license(), swscale_configuration());

    /* What HypoDJ reaches through mpv. */
    const char *enc[] = {"pcm_s16le", "pcm_f32le"};
    for (size_t i = 0; i < sizeof enc / sizeof *enc; i++)
        need(avcodec_find_encoder_by_name(enc[i]) != NULL, "encoder", enc[i]);
    const char *dec[] = {"mp3float", "flac", "aac", "alac", "vorbis", "opus", "pcm_s16le", "wavpack"};
    for (size_t i = 0; i < sizeof dec / sizeof *dec; i++)
        need(avcodec_find_decoder_by_name(dec[i]) != NULL, "decoder", dec[i]);
    need(av_guess_format("wav", NULL, NULL) != NULL, "muxer", "wav");
    const char *dem[] = {"mp3", "flac", "ogg", "mov", "wav", "matroska", "aac", "wv"};
    for (size_t i = 0; i < sizeof dem / sizeof *dem; i++)
        need(av_find_input_format(dem[i]) != NULL, "demuxer", dem[i]);
    const char *flt[] = {"volume", "astats", "asetnsamples", "aresample", "abuffer", "abuffersink"};
    for (size_t i = 0; i < sizeof flt / sizeof *flt; i++)
        need(avfilter_get_by_name(flt[i]) != NULL, "filter", flt[i]);
    const char *proto[] = {"file", "http", "https", "tls"};
    for (size_t i = 0; i < sizeof proto / sizeof *proto; i++) {
        void *it = NULL;
        const char *p;
        int found = 0;
        while ((p = avio_enum_protocols(&it, 0)))
            found |= strcmp(p, proto[i]) == 0;
        need(found, "protocol", proto[i]);
    }

    /* libmpv: its own build record, then a file-output encode. */
    write_tone(tone);
    remove(out);
    remove(log);
    mpv_handle *h = mpv_new(log);
    mpv_set_option_string(h, "o", out);
    mpv_set_option_string(h, "of", "wav");
    mpv_set_option_string(h, "oac", "pcm_s16le");
    if (mpv_initialize(h) < 0) {
        fail("mpv_initialize (encode)", NULL);
        return 1;
    }
    char *conf = mpv_get_property_string(h, "mpv-configuration");
    printf("mpv-configuration: %s\n", conf ? conf : "(none)");
    if (!conf || !strstr(conf, "-Dgpl=false"))
        fail("mpv", "configuration lacks -Dgpl=false");
    mpv_free(conf);
    const char *cmd[] = {"loadfile", tone, NULL};
    if (mpv_command(h, cmd) < 0)
        fail("mpv loadfile (encode)", NULL);
    int r = wait_end(h, 30, NULL);
    mpv_terminate_destroy(h);
    printf("encode end reason: %d\n", r);
    if (r != MPV_END_FILE_REASON_EOF)
        fail("encode to wav", "the file did not play to its end");

    char *text = slurp(log);
    const char *features = text ? strstr(text, "List of enabled features: ") : NULL;
    if (!features) {
        fail("mpv log", "no \"List of enabled features\" line");
    } else {
        const char *end = strchr(features, '\n');
        printf("mpv %.*s\n", (int)(end ? end - features : (long)strlen(features)), features);
        char line[8192];
        snprintf(line, sizeof line, "%.*s", (int)(end ? end - features : (long)strlen(features)),
                 features + strlen("List of enabled features: "));
        if (has_word(line, "gpl"))
            fail("mpv", "the feature list names gpl");
#ifdef __APPLE__
        if (!has_word(line, "coreaudio"))
            fail("mpv", "the feature list lacks coreaudio");
#endif
    }
    free(text);

    FILE *f = fopen(out, "rb");
    long size = -1;
    char riff[12] = {0};
    if (f) {
        if (fread(riff, 1, sizeof riff, f) != sizeof riff)
            riff[0] = 0;
        fseek(f, 0, SEEK_END);
        size = ftell(f);
        fclose(f);
    }
    printf("encoded wav: %ld bytes\n", size);
    if (size < 44 + 44100 * 4 / 2 || memcmp(riff, "RIFF", 4) || memcmp(riff + 8, "WAVE", 4))
        fail("encode to wav", "no WAV with at least half a second of PCM was written");

    /* The level meter: a labelled astats node read through af-metadata. */
    h = mpv_new(NULL);
    mpv_set_option_string(h, "ao", "null");
    mpv_set_option_string(h, "af", "@viz:astats=metadata=1:reset=1");
    if (mpv_initialize(h) < 0) {
        fail("mpv_initialize (viz)", NULL);
        return 1;
    }
    mpv_observe_property(h, 0, "af-metadata/viz", MPV_FORMAT_NODE);
    if (mpv_command(h, cmd) < 0)
        fail("mpv loadfile (viz)", NULL);
    wait_end(h, 30, viz_change);
    mpv_terminate_destroy(h);
    if (!viz_seen)
        fail("astats viz", "af-metadata/viz never reported lavfi.astats.Overall.RMS_level");

    printf(failures ? "lgpl-gate: %d failure(s)\n" : "lgpl-gate: all checks passed\n", failures);
    return failures ? 1 : 0;
}
