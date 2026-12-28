// The crash guard of Windows GNU builds (x86-64): what `guard.c` does with `__try`, which GCC does
// not have. `loopcraft_guarded` is a function whose exception handler is ours: the system calls it
// for a fault that nothing between it and the plugin's code handled, and it unwinds to the end of
// `loopcraft_guarded`, which then returns the exception's code. 0 when the body returned normally.
#include <windows.h>

// The exceptions GCC's own unwinding is made of (a Rust panic on its way): not the plugin's.
#define GCC_THROW 0x20474343ul
#define GCC_UNWIND 0x21474343ul
#define GCC_FORCED 0x22474343ul
// Set while frames are being unwound, when a handler is not to handle anything.
#define UNWINDING 0x66ul

extern char loopcraft_guard_landed[];

EXCEPTION_DISPOSITION loopcraft_guard_handler(EXCEPTION_RECORD *record, void *frame, CONTEXT *context, DISPATCHER_CONTEXT *dispatcher) {
    (void)context;
    DWORD code = record->ExceptionCode;
    if ((record->ExceptionFlags & UNWINDING) != 0 || code == GCC_THROW || code == GCC_UNWIND || code == GCC_FORCED) {
        return ExceptionContinueSearch;
    }
    // Does not return: it goes on at `loopcraft_guard_landed`, in the guarded call's own frame.
    RtlUnwindEx(frame, loopcraft_guard_landed, record, (PVOID)(ULONG_PTR)(code == 0 ? 1 : code), dispatcher->ContextRecord, dispatcher->HistoryTable);
    return ExceptionContinueSearch;
}

// unsigned long loopcraft_guarded(void (*body)(void *context), void *context)
__asm__(
    ".text\n"
    ".p2align 4\n"
    ".globl loopcraft_guarded\n"
    ".globl loopcraft_guard_landed\n"
    ".def loopcraft_guarded; .scl 2; .type 32; .endef\n"
    ".seh_proc loopcraft_guarded\n"
    "loopcraft_guarded:\n"
    "    pushq %rbp\n"
    "    .seh_pushreg %rbp\n"
    "    subq $32, %rsp\n"
    "    .seh_stackalloc 32\n"
    "    .seh_endprologue\n"
    "    .seh_handler loopcraft_guard_handler, @except\n"
    "    movq %rcx, %rax\n"
    "    movq %rdx, %rcx\n"
    "    call *%rax\n"
    "    xorl %eax, %eax\n"
    "loopcraft_guard_landed:\n"
    "    nop\n"
    "    addq $32, %rsp\n"
    "    popq %rbp\n"
    "    ret\n"
    "    .seh_endproc\n");
