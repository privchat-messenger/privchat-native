import os
p = os.path.join(os.environ.get("RAIZ", os.path.expanduser("~/monero-fase0")), "monero/contrib/depends/packages/boost.mk")
s = open(p).read()
if "PTHREAD_STACK_MIN" in s:
    print("ya estaba")
else:
    old = "  patch -p1 < $($(package)_patch_dir)/fix_arm_arch.patch &&\\\n"
    assert s.count(old) == 1, "no encontrado"
    new = old + '  sed -i "s/#if PTHREAD_STACK_MIN > 0/#ifdef PTHREAD_STACK_MIN/" boost/thread/pthread/thread_data.hpp &&\\\n'
    s = s.replace(old, new)
    open(p, "w").write(s)
    print("parcheado")
