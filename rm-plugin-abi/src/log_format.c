#include <stdarg.h>
#include <stdlib.h>
#include <stddef.h>

#ifdef _MSC_VER
#include <wchar.h>
#else
extern int __cdecl _vscwprintf(const wchar_t *, va_list);
extern int __cdecl _vsnwprintf(wchar_t *, size_t, const wchar_t *, va_list);
#endif

extern void __stdcall RmLog(void *rm, int level, const wchar_t *message);

void __cdecl rm_format_log(void *rm, int level, const wchar_t *format, ...) {
    if (!format || level == 4) return;
    va_list args;
    va_start(args, format);
    int length = _vscwprintf(format, args);
    va_end(args);
    if (length < 0) return;
    size_t size = (size_t)length + 1;
    wchar_t *message = malloc(size * sizeof(*message));
    if (!message) return;
    va_start(args, format);
    int written = _vsnwprintf(message, size, format, args);
    va_end(args);
    if (written >= 0) {
        message[written] = 0;
        RmLog(rm, level, message);
    }
    free(message);
}
