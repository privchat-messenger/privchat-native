# PrivChat — la biblioteca `privchat_traductor` sobre bergamot-translator.
#
# No es un proyecto suelto: se compila DESDE DENTRO del de bergamot, como un
# subdirectorio más, para heredar exactamente las mismas opciones y
# definiciones con las que se compila `src/translator` (las cabeceras de
# Marian cambian de forma según esas definiciones). Lo engancha una línea que
# los guiones añaden al final del CMakeLists.txt de bergamot:
#
#   if(PRIVCHAT_TRADUCTOR_DIR)
#     add_subdirectory(${PRIVCHAT_TRADUCTOR_DIR} privchat_traductor)
#   endif()
#
# -DPRIVCHAT_ESTATICA=ON (iPhone): solo la API C, en una .a para el cinterop.
option(PRIVCHAT_ESTATICA "Biblioteca estática con solo la API C (iOS)" OFF)

if(PRIVCHAT_ESTATICA)
  add_library(privchat_traductor STATIC src/traductor.cpp)
else()
  add_library(privchat_traductor SHARED src/traductor.cpp src/jni.cpp)
  if(NOT ANDROID)
    # jni.h: el del JDK que se le diga (el del NDK va en su sysroot).
    if(NOT PRIVCHAT_JAVA_HOME)
      message(FATAL_ERROR "falta -DPRIVCHAT_JAVA_HOME=<JDK con include/jni.h>")
    endif()
    target_include_directories(privchat_traductor PRIVATE "${PRIVCHAT_JAVA_HOME}/include")
    if(WIN32)
      target_include_directories(privchat_traductor PRIVATE "${PRIVCHAT_JAVA_HOME}/include/win32")
    elseif(APPLE)
      target_include_directories(privchat_traductor PRIVATE "${PRIVCHAT_JAVA_HOME}/include/darwin")
    else()
      target_include_directories(privchat_traductor PRIVATE "${PRIVCHAT_JAVA_HOME}/include/linux")
    endif()
  endif()
endif()

target_include_directories(privchat_traductor PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
target_link_libraries(privchat_traductor PRIVATE bergamot-translator)
set_target_properties(privchat_traductor PROPERTIES POSITION_INDEPENDENT_CODE ON)
if(NOT PRIVCHAT_ESTATICA)
  set_target_properties(privchat_traductor PROPERTIES CXX_VISIBILITY_PRESET hidden VISIBILITY_INLINES_HIDDEN ON)
  # En la estática (iOS) las pc_trad_* tienen que verse: lo demás lo esconde
  # el enlace parcial de construir-apple.sh (-exported_symbols_list).
endif()

if(NOT PRIVCHAT_ESTATICA)
  if(MSVC)
    # Solo salen los Java_* (JNIEXPORT). Sin DLL de C++ que repartir (/MT lo hereda).
    set_target_properties(privchat_traductor PROPERTIES LINK_FLAGS_RELEASE "/NODEFAULTLIB:MSVCRT /LTCG")
  elseif(APPLE)
    # Solo salen los Java_*: Marian, sentencepiece y su zlib no quedan a la vista.
    target_link_options(privchat_traductor PRIVATE -Wl,-dead_strip
      "-Wl,-exported_symbol,_Java_es_secureaudit_p2pmsg_traduccion_TraductorNativo_*")
  else()
    # Nada de Marian, sentencepiece ni pcre2 a la vista de las otras bibliotecas
    # del proceso; pila no ejecutable; páginas de 16 KiB (Android 15+).
    target_link_options(privchat_traductor PRIVATE
      -Wl,--exclude-libs,ALL -Wl,--no-undefined -Wl,-z,noexecstack -Wl,-z,relro,-z,now
      -Wl,-z,max-page-size=16384 -Wl,--gc-sections)
    if(ANDROID)
      target_link_options(privchat_traductor PRIVATE -static-libstdc++)
    else()
      target_link_options(privchat_traductor PRIVATE -static-libstdc++ -static-libgcc)
    endif()
  endif()
endif()
