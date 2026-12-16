# PrivChat — la biblioteca `privchat_voz` sobre whisper.cpp (MIT, commit
# 19788774). Proyecto propio que mete whisper.cpp como subdirectorio:
#
#   cmake -S voz-jni -B <salida> -DWHISPER_DIR=<whisper.cpp> [-DPRIVCHAT_JAVA_HOME=<JDK>]
#
# Solo CPU (ni Metal, ni CoreML, ni Vulkan, ni OpenMP) y nunca para «esta
# máquina»: en x86-64, AVX2 + FMA + F16C + BMI2, que voz.cpp comprueba antes
# de cargar; en ARM, NEON de base.
#
# -DPRIVCHAT_ESTATICA=ON (iPhone): solo la API C, en una .a para el cinterop.
cmake_minimum_required(VERSION 3.16)
project(privchat_voz C CXX)

option(PRIVCHAT_ESTATICA "Biblioteca estática con solo la API C (iOS)" OFF)
if(NOT WHISPER_DIR)
  message(FATAL_ERROR "falta -DWHISPER_DIR=<carpeta de whisper.cpp>")
endif()

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
if(MSVC)
  # Sin DLL de C++ que repartir.
  set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded")
else()
  add_compile_options(-ffunction-sections -fdata-sections)
endif()

set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
set(GGML_NATIVE OFF CACHE BOOL "" FORCE)
set(GGML_OPENMP OFF CACHE BOOL "" FORCE)
set(GGML_CCACHE OFF CACHE BOOL "" FORCE)
set(GGML_METAL OFF CACHE BOOL "" FORCE)
set(GGML_VULKAN OFF CACHE BOOL "" FORCE)
set(GGML_BLAS OFF CACHE BOOL "" FORCE)
set(WHISPER_COREML OFF CACHE BOOL "" FORCE)
set(WHISPER_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
set(WHISPER_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(WHISPER_BUILD_SERVER OFF CACHE BOOL "" FORCE)
add_subdirectory("${WHISPER_DIR}" whisper EXCLUDE_FROM_ALL)

if(PRIVCHAT_ESTATICA)
  add_library(privchat_voz STATIC src/voz.cpp)
else()
  add_library(privchat_voz SHARED src/voz.cpp src/jni.cpp)
  if(NOT ANDROID)
    # jni.h: el del JDK que se le diga (el del NDK va en su sysroot).
    if(NOT PRIVCHAT_JAVA_HOME)
      message(FATAL_ERROR "falta -DPRIVCHAT_JAVA_HOME=<JDK con include/jni.h>")
    endif()
    target_include_directories(privchat_voz PRIVATE "${PRIVCHAT_JAVA_HOME}/include")
    if(WIN32)
      target_include_directories(privchat_voz PRIVATE "${PRIVCHAT_JAVA_HOME}/include/win32")
    elseif(APPLE)
      target_include_directories(privchat_voz PRIVATE "${PRIVCHAT_JAVA_HOME}/include/darwin")
    else()
      target_include_directories(privchat_voz PRIVATE "${PRIVCHAT_JAVA_HOME}/include/linux")
    endif()
  endif()
endif()

target_include_directories(privchat_voz PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}")
target_link_libraries(privchat_voz PRIVATE whisper)

if(NOT PRIVCHAT_ESTATICA)
  set_target_properties(privchat_voz PROPERTIES CXX_VISIBILITY_PRESET hidden VISIBILITY_INLINES_HIDDEN ON)
  if(MSVC)
    # Solo salen los Java_* (JNIEXPORT).
  elseif(APPLE)
    target_link_options(privchat_voz PRIVATE -Wl,-dead_strip
      "-Wl,-exported_symbol,_Java_es_secureaudit_p2pmsg_traduccion_VozNativa_*")
  else()
    # Nada de whisper ni de ggml a la vista de las otras bibliotecas del
    # proceso; pila no ejecutable; páginas de 16 KiB (Android 15+).
    target_link_options(privchat_voz PRIVATE
      -Wl,--exclude-libs,ALL -Wl,--no-undefined -Wl,-z,noexecstack -Wl,-z,relro,-z,now
      -Wl,-z,max-page-size=16384 -Wl,--gc-sections)
    if(ANDROID)
      target_link_options(privchat_voz PRIVATE -static-libstdc++)
    else()
      target_link_options(privchat_voz PRIVATE -static-libstdc++ -static-libgcc)
    endif()
  endif()
endif()
