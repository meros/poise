// A small GTK 4 app for live-switch tests: a layer-shell bar and a window, a screen lock, or a
// "parked" program without a window.
// Declares what it needs itself, so it builds with only the libraries:
//   cc gtk-probe.c -o gtk-probe $GTK/lib/libgtk-4.so.1 $LAYER/lib/libgtk4-layer-shell.so \
//      $GLIB/lib/libgobject-2.0.so.0 $GLIB/lib/libglib-2.0.so.0
// Run it with MALLOC_PERTURB_=85, so that a use of freed memory always crashes.
#include <stdio.h>
#include <string.h>

typedef struct _GtkWidget GtkWidget;
typedef struct _GObject GObject;
void gtk_init(void);
GtkWidget *gtk_window_new(void);
GtkWidget *gtk_entry_new(void);
void gtk_window_set_child(GtkWidget *, GtkWidget *);
void gtk_window_set_title(GtkWidget *, const char *);
void gtk_window_set_default_size(GtkWidget *, int, int);
void gtk_window_present(GtkWidget *);
void gtk_layer_init_for_window(GtkWidget *);
void gtk_layer_set_anchor(GtkWidget *, int, int);
void gtk_layer_auto_exclusive_zone_enable(GtkWidget *);
void *gtk_session_lock_instance_new(void);
int gtk_session_lock_instance_lock(void *);
void gtk_session_lock_instance_assign_window_to_monitor(void *, GtkWidget *, void *);
unsigned long g_signal_connect_data(void *, const char *, void *, void *, void *, int);
int g_main_context_iteration(void *, int);
unsigned g_timeout_add(unsigned, int (*)(void *), void *);

static void on_monitor(void *lock, void *monitor, void *data) {
  GtkWidget *w = gtk_window_new();
  gtk_window_set_child(w, gtk_entry_new());
  gtk_session_lock_instance_assign_window_to_monitor(lock, w, monitor);
  puts("lock window");
}
static int tick(void *data) { puts("alive"); return 1; }

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IOLBF, 0);
  gtk_init();
  if (argc > 1 && !strcmp(argv[1], "lock")) {
    void *lock = gtk_session_lock_instance_new();
    g_signal_connect_data(lock, "monitor", (void *)on_monitor, NULL, NULL, 0);
    gtk_session_lock_instance_lock(lock);
  } else if (argc < 2 || strcmp(argv[1], "parked")) {
    GtkWidget *bar = gtk_window_new();
    gtk_layer_init_for_window(bar);
    gtk_layer_set_anchor(bar, 0, 1);  // left
    gtk_layer_set_anchor(bar, 1, 1);  // right
    gtk_layer_set_anchor(bar, 2, 1);  // top
    gtk_layer_auto_exclusive_zone_enable(bar);
    gtk_window_set_child(bar, gtk_entry_new());
    gtk_window_present(bar);
    GtkWidget *w = gtk_window_new();
    gtk_window_set_title(w, "probe");
    gtk_window_set_default_size(w, 400, 300);
    gtk_window_set_child(w, gtk_entry_new());
    gtk_window_present(w);
  }
  g_timeout_add(200, tick, NULL);
  for (;;) g_main_context_iteration(NULL, 1);
}
