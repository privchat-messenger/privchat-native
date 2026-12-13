// Lyrebird DENTRO del proceso, para el iPhone.
//
// En Android y en los tres escritorios, lyrebird es un programa aparte que
// arti lanza (transporte «gestionado»). iOS no deja lanzar procesos hijos, asi
// que aqui va EL MISMO lyrebird del Tor Project compilado como biblioteca
// (`-buildmode=c-archive`), y arranca su bucle de siempre dentro de la app;
// arti lo usa como transporte «no gestionado» apuntando al puerto que abre.
//
// Lo importante: **no se reimplementa obfs4**. Este fichero solo pone las
// variables de entorno que lyrebird espera de un gestor de transportes, llama
// a su `main()` tal cual, y lee de su salida estandar el puerto que anuncia.
// Lo que viaja por el cable es la implementacion de referencia, byte a byte.
//
// Ver docs/diseno-puentes-apple.md §4.bis.
package main

// #include <stdlib.h>
import "C"

import (
	"bufio"
	"os"
	"strings"
	"sync"
	"syscall"
	"time"
)

var (
	mu       sync.Mutex // el arranque y la parada
	muP      sync.Mutex // solo los puertos: el lector los escribe MIENTRAS
	                    // IniciarSocks espera, asi que no puede ser el mismo
	                    // cerrojo (si no, el lector se queda bloqueado y la
	                    // primera llamada devuelve vacio).
	enMarcha bool
	puertos  = map[string]string{} // transporte -> "127.0.0.1:puerto"
	original   *os.File
	tuberia    *os.File
	fdGuardado = -1
	terminado chan struct{}
)

// IniciarSocks arranca lyrebird para los transportes pedidos ("obfs4",
// "obfs4,webtunnel"...) y devuelve la direccion SOCKS del primero, o "" si no
// levanto. `estado` es una carpeta escribible de la app. La cadena devuelta la
// libera quien llama (free).
//
//export IniciarSocks
func IniciarSocks(transportes *C.char, estado *C.char) *C.char {
	mu.Lock()
	defer mu.Unlock()
	if enMarcha {
		return C.CString(primero())
	}
	lista := C.GoString(transportes)
	if lista == "" {
		lista = "obfs4"
	}
	os.Setenv("TOR_PT_MANAGED_TRANSPORT_VER", "1")
	os.Setenv("TOR_PT_STATE_LOCATION", C.GoString(estado))
	os.Setenv("TOR_PT_CLIENT_TRANSPORTS", lista)
	os.Unsetenv("TOR_PT_EXIT_ON_STDIN_CLOSE")
	os.Unsetenv("TOR_PT_SERVER_TRANSPORTS")

	// lyrebird habla con su gestor por la salida estandar: se le pone una
	// tuberia delante para leer las lineas CMETHOD y quedarse con el puerto.
	// Hay que cambiar el DESCRIPTOR 1, no solo `os.Stdout`: la biblioteca de
	// transportes (goptlib) se queda con el suyo al arrancar, y reasignar la
	// variable de Go no la alcanza (visto en el simulador: escribia CMETHOD
	// por la salida de verdad y aqui no llegaba nada).
	lector, escritor, err := os.Pipe()
	if err != nil {
		return C.CString("")
	}
	guardado, err := syscall.Dup(1)
	if err != nil {
		return C.CString("")
	}
	if err := syscall.Dup2(int(escritor.Fd()), 1); err != nil {
		return C.CString("")
	}
	fdGuardado = guardado
	original, tuberia = os.Stdout, escritor
	os.Stdout = escritor
	terminado = make(chan struct{})
	listo := make(chan struct{})
	go leer(lector, listo)
	// `main()` de lyrebird analiza os.Args con el paquete flag. Dentro de la
	// app, os.Args trae los argumentos de PrivChat (`--estrenar`...), que
	// lyrebird no conoce: imprimia su ayuda y no levantaba nada. Se le dejan
	// solo su nombre mientras arranca.
	argsApp := os.Args
	os.Args = []string{"lyrebird"}
	go func() {
		defer close(terminado)
		defer func() {
			// Si lyrebird se va por su cuenta, que no se lleve la app por
			// delante: sin puentes se sigue saliendo por Tor directo.
			if r := recover(); r != nil {
				muP.Lock()
				puertos = map[string]string{}
				muP.Unlock()
			}
		}()
		main()
	}()
	// Se restauran en cuanto arranca: nadie mas los mira, pero dejarlos
	// cambiados seria una sorpresa para quien lea os.Args despues.
	defer func() { os.Args = argsApp }()
	select {
	case <-listo:
	case <-time.After(20 * time.Second):
	}
	enMarcha = true
	return C.CString(primero())
}

// PararSocks deja de aceptar conexiones nuevas. lyrebird no tiene apagado
// ordenado como biblioteca, asi que se cierra la tuberia y se olvidan los
// puertos: las conexiones vivas las cierra arti al parar Tor.
//
//export PararSocks
func PararSocks() {
	mu.Lock()
	defer mu.Unlock()
	if !enMarcha {
		return
	}
	if tuberia != nil {
		tuberia.Close()
		tuberia = nil
	}
	if original != nil {
		os.Stdout = original
	}
	if fdGuardado >= 0 {
		syscall.Dup2(fdGuardado, 1)
		syscall.Close(fdGuardado)
		fdGuardado = -1
	}
	muP.Lock()
	puertos = map[string]string{}
	muP.Unlock()
	enMarcha = false
}

// DireccionDe devuelve la direccion SOCKS de un transporte concreto, o "".
//
//export DireccionDe
func DireccionDe(transporte *C.char) *C.char {
	muP.Lock()
	defer muP.Unlock()
	return C.CString(puertos[C.GoString(transporte)])
}

func primero() string {
	muP.Lock()
	defer muP.Unlock()
	for _, v := range puertos {
		return v
	}
	return ""
}

// Lee la conversacion del gestor de transportes: «CMETHOD obfs4 socks5 IP:puerto».
func leer(lector *os.File, listo chan struct{}) {
	sc := bufio.NewScanner(lector)
	avisado := false
	for sc.Scan() {
		campos := strings.Fields(sc.Text())
		if len(campos) >= 4 && campos[0] == "CMETHOD" {
			muP.Lock()
			puertos[campos[1]] = campos[3]
			muP.Unlock()
		}
		if !avisado && (strings.HasPrefix(sc.Text(), "CMETHODS DONE") || strings.HasPrefix(sc.Text(), "CMETHOD-ERROR")) {
			avisado = true
			close(listo)
		}
	}
}
