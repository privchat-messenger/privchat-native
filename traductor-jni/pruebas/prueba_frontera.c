/* Prueba de la envoltura: carga desde memoria y traduce lo que llega por argumentos.
 * uso: prueba <modelo> <lista> <vocab> <texto>... */
#include <stdio.h>
#include <stdlib.h>
#include "privchat_traductor.h"

static unsigned char *leer(const char *ruta, size_t *n) {
  FILE *f = fopen(ruta, "rb");
  if (!f) { perror(ruta); exit(2); }
  fseek(f, 0, SEEK_END); *n = (size_t)ftell(f); fseek(f, 0, SEEK_SET);
  unsigned char *b = malloc(*n);
  if (fread(b, 1, *n, f) != *n) exit(2);
  fclose(f);
  return b;
}

int main(int argc, char **argv) {
  if (argc < 5) return 1;
  size_t nm, nl, nv; char err[256] = "";
  unsigned char *m = leer(argv[1], &nm), *l = leer(argv[2], &nl), *v = leer(argv[3], &nv);
  long long id = pc_trad_cargar(m, nm, l, nl, v, nv, NULL, 0, err, sizeof err);
  free(m); free(l); free(v);                      /* la biblioteca tiene su copia */
  if (!id) { fprintf(stderr, "cargar: %s\n", err); return 3; }
  for (int i = 4; i < argc; i++) {
    char *t = pc_trad_traducir(id, argv[i], err, sizeof err);
    if (!t) { fprintf(stderr, "traducir: %s\n", err); return 4; }
    printf("%s\n", t);
    pc_trad_liberar(t);
  }
  char *malo = pc_trad_traducir(id + 7, "hola", err, sizeof err);
  printf("id falso -> %s (%s)\n", malo ? "TEXTO?!" : "NULL", err);
  printf("soltar=%d cargados=%d soltar otra vez=%d\n", pc_trad_soltar(id), pc_trad_cargados(), pc_trad_soltar(id));
  return 0;
}
