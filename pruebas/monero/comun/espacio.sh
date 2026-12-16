#!/usr/bin/env bash
# Para la prueba si C: (donde vive también el disco de WSL) baja de 15 GB libres.
# Uso: source comun/espacio.sh; comprobar_espacio
comprobar_espacio() {
  local libre_gb
  libre_gb=$(df -BG --output=avail /mnt/c 2>/dev/null | tail -1 | tr -dc '0-9')
  [ -z "$libre_gb" ] && libre_gb=$(df -BG --output=avail / | tail -1 | tr -dc '0-9')
  if [ "$libre_gb" -lt "${MINIMO_GB:-15}" ]; then
    echo "PARO: C: tiene ${libre_gb} GB libres (< ${MINIMO_GB:-15} GB). El ext4.vhdx de WSL está en C:." >&2
    return 1
  fi
  echo "espacio: ${libre_gb} GB libres en C:"
}
