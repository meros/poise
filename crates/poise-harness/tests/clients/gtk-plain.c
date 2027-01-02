// A plain window of GTK 3 or GTK 4, without a header bar of its own, which says each 200 ms how high
// the window and what is in it are. They differ when GTK draws a title bar.
// Declares what it needs itself, so it builds with only the libraries:
//   cc -DGTK=4 gtk-plain.c -o gtk4-plain $GTK4/lib/libgtk-4.so.1 $GLIB/lib/libgobject-2.0.so.0 \
//      $GLIB/lib/libglib-2.0.so.0
//   cc -DGTK=3 gtk-plain.c -o gtk3-plain $GTK3/lib/libgtk-3.so.0 (and the same two)
// With the argument `own` it has a header bar.
#include <stdio.h>

typedef struct _GtkWidget GtkWidget;
GtkWidget *gtk_entry_new(void);
GtkWidget *gtk_header_bar_new(void);
void gtk_window_set_titlebar(GtkWidget *, GtkWidget *);
void gtk_window_set_title(GtkWidget *, const char *);
void gtk_window_set_default_size(GtkWidget *, int, int);
int gtk_widget_get_allocated_height(GtkWidget *);
int g_main_context_iteration(void *, int);
void g_set_prgname(const char *);
unsigned g_timeout_add(unsigned, int (*)(void *), void *);
#if GTK == 4
void gtk_init(void);
GtkWidget *gtk_window_new(void);
void gtk_window_set_child(GtkWidget *, GtkWidget *);
void gtk_window_present(GtkWidget *);
#else
void gtk_init(int *, char ***);
GtkWidget *gtk_window_new(int);
void gtk_container_add(GtkWidget *, GtkWidget *);
void gtk_widget_show_all(GtkWidget *);
#endif

static GtkWidget *window, *child;
static int tick(void *data) {
  printf("%d %d\n", gtk_widget_get_allocated_height(window), gtk_widget_get_allocated_height(child));
  return 1;
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IOLBF, 0);
  // GTK 3 calls a window with a header bar by the name of the program.
  g_set_prgname("plain");
#if GTK == 4
  gtk_init();
  window = gtk_window_new();
#else
  gtk_init(NULL, NULL);
  window = gtk_window_new(0);
#endif
  child = gtk_entry_new();
  gtk_window_set_title(window, "plain");
  gtk_window_set_default_size(window, 400, 300);
  if (argc > 1) gtk_window_set_titlebar(window, gtk_header_bar_new());
#if GTK == 4
  gtk_window_set_child(window, child);
  gtk_window_present(window);
#else
  gtk_container_add(window, child);
  gtk_widget_show_all(window);
#endif
  g_timeout_add(200, tick, NULL);
  for (;;) g_main_context_iteration(NULL, 1);
}
