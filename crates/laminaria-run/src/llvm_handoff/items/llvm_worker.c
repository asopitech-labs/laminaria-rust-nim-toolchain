/*
 * Standalone LLVM 14 worker for the Linux x86-64 item handoff. These are
 * declarations from the stable C API, so bootstrap needs the shared library
 * already used by llc and can run without installing development headers.
 * Each request owns a fresh context, pass pipeline and object buffer.
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct LLVMOpaqueContext *Context;
typedef struct LLVMOpaqueMemoryBuffer *Buffer;
typedef struct LLVMOpaqueModule *Module;
typedef struct LLVMTarget *Target;
typedef struct LLVMOpaqueTargetMachine *Machine;
typedef struct LLVMOpaquePassBuilderOptions *Options;
typedef struct LLVMOpaqueError *Error;

enum { CodeGenNone = 0, CodeGenDefault = 2, RelocPIC = 2, CodeModelDefault = 0, ObjectFile = 1 };

extern void LLVMInitializeX86TargetInfo(void);
extern void LLVMInitializeX86Target(void);
extern void LLVMInitializeX86TargetMC(void);
extern void LLVMInitializeX86AsmPrinter(void);
extern Context LLVMContextCreate(void);
extern void LLVMContextDispose(Context);
extern Buffer LLVMCreateMemoryBufferWithMemoryRangeCopy(const char *, size_t, const char *);
extern int LLVMParseIRInContext(Context, Buffer, Module *, char **);
extern void LLVMDisposeModule(Module);
extern void LLVMDisposeMessage(char *);
extern int LLVMVerifyModule(Module, int, char **);
extern void LLVMDisposeMemoryBuffer(Buffer);
extern const char *LLVMGetBufferStart(Buffer);
extern size_t LLVMGetBufferSize(Buffer);
extern int LLVMGetTargetFromTriple(const char *, Target *, char **);
extern Machine LLVMCreateTargetMachine(Target, const char *, const char *, const char *,
                                       int, int, int);
extern void LLVMDisposeTargetMachine(Machine);
extern Options LLVMCreatePassBuilderOptions(void);
extern void LLVMDisposePassBuilderOptions(Options);
extern Error LLVMRunPasses(Module, const char *, Machine, Options);
extern char *LLVMGetErrorMessage(Error);
extern void LLVMDisposeErrorMessage(char *);
extern int LLVMTargetMachineEmitToMemoryBuffer(Machine, Module, int, char **, Buffer *);

static int reply(unsigned char failed, const char *data, uint64_t length) {
    return fwrite(&failed, 1, 1, stdout) == 1 &&
           fwrite(&length, sizeof length, 1, stdout) == 1 &&
           fwrite(data, 1, length, stdout) == length &&
           fflush(stdout) == 0;
}

static int emit(Machine machine, const char *pipeline, const char *ir, size_t size) {
    Context context = LLVMContextCreate();
    Buffer input = LLVMCreateMemoryBufferWithMemoryRangeCopy(ir, size, "laminaria");
    Module module = NULL;
    char *message = NULL;
    int sent;
    /* LLVMParseIRInContext consumes input; LLVMReturnStatusAction is 2. */
    if (LLVMParseIRInContext(context, input, &module, &message) ||
        LLVMVerifyModule(module, 2, &message)) {
        sent = reply(1, message, strlen(message));
    } else {
        LLVMDisposeMessage(message);
        message = NULL;
        Options options = LLVMCreatePassBuilderOptions();
        Error error = LLVMRunPasses(module, pipeline, machine, options);
        LLVMDisposePassBuilderOptions(options);
        if (error) {
            char *details = LLVMGetErrorMessage(error);
            sent = reply(1, details, strlen(details));
            LLVMDisposeErrorMessage(details);
        } else {
            Buffer object = NULL;
            if (LLVMTargetMachineEmitToMemoryBuffer(machine, module, ObjectFile, &message, &object)) {
                sent = reply(1, message, strlen(message));
            } else {
                sent = reply(0, LLVMGetBufferStart(object), LLVMGetBufferSize(object));
                LLVMDisposeMemoryBuffer(object);
            }
        }
    }
    LLVMDisposeMessage(message);
    if (module) {
        LLVMDisposeModule(module);
    }
    LLVMContextDispose(context);
    return sent;
}

int main(int argc, char **argv) {
    if (argc != 3) {
        return 2;
    }
    int level;
    const char *pipeline;
    if (!strcmp(argv[2], "baseline")) {
        level = CodeGenNone;
        pipeline = "default<O0>";
    } else if (!strcmp(argv[2], "optimized")) {
        level = CodeGenDefault;
        pipeline = "default<O2>";
    } else {
        return 2;
    }
    LLVMInitializeX86TargetInfo();
    LLVMInitializeX86Target();
    LLVMInitializeX86TargetMC();
    LLVMInitializeX86AsmPrinter();
    Target target;
    char *message = NULL;
    if (LLVMGetTargetFromTriple(argv[1], &target, &message)) {
        fputs(message, stderr);
        LLVMDisposeMessage(message);
        return 2;
    }
    Machine machine = LLVMCreateTargetMachine(target, argv[1], "generic", "",
                                              level, RelocPIC, CodeModelDefault);
    if (!machine) {
        return 2;
    }
    int status = 0;
    for (;;) {
        uint64_t length;
        size_t header = fread(&length, 1, sizeof length, stdin);
        if (header == 0 && feof(stdin)) {
            break;
        }
        if (header != sizeof length || length == 0) {
            status = 2;
            break;
        }
        char *ir = malloc(length);
        if (!ir || fread(ir, 1, length, stdin) != length || !emit(machine, pipeline, ir, length)) {
            status = 2;
        }
        free(ir);
        if (status) {
            break;
        }
    }
    LLVMDisposeTargetMachine(machine);
    return status;
}
