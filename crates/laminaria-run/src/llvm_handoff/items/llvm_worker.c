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
typedef struct LLVMOpaqueValue *Value;
typedef struct LLVMOpaqueBasicBlock *Block;
typedef struct LLVMOpaqueType *Type;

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
extern Value LLVMGetFirstFunction(Module);
extern Value LLVMGetNextFunction(Value);
extern Block LLVMGetFirstBasicBlock(Value);
extern Block LLVMGetNextBasicBlock(Block);
extern Value LLVMGetFirstInstruction(Block);
extern Value LLVMGetNextInstruction(Value);
extern Value LLVMIsAReturnInst(Value);
extern Value LLVMIsAConstantInt(Value);
extern int LLVMGetNumOperands(Value);
extern Value LLVMGetOperand(Value, unsigned);
extern Type LLVMTypeOf(Value);
extern unsigned LLVMGetIntTypeWidth(Type);
extern long long LLVMConstIntGetSExtValue(Value);
extern unsigned LLVMCountParams(Value);
extern Value LLVMGetParam(Value, unsigned);
extern const char *LLVMGetValueName2(Value, size_t *);

static int reply(unsigned char failed, const char *data, uint64_t length) {
    return fwrite(&failed, 1, 1, stdout) == 1 &&
           fwrite(&length, sizeof length, 1, stdout) == 1 &&
           fwrite(data, 1, length, stdout) == length &&
           fflush(stdout) == 0;
}

/* Only a complete single-instruction function is an exact return proof.
 * In particular a call, trap, volatile operation or loop left by LLVM
 * disqualifies the definition, regardless of its return value. */
static unsigned return_proof(Value function, int32_t *result) {
    Block block = LLVMGetFirstBasicBlock(function);
    if (!block || LLVMGetNextBasicBlock(block))
        return 0;
    Value ret = LLVMGetFirstInstruction(block);
    if (!ret || LLVMGetNextInstruction(ret) || !LLVMIsAReturnInst(ret) ||
        LLVMGetNumOperands(ret) != 1)
        return 0;
    Value value = LLVMGetOperand(ret, 0);
    if (LLVMIsAConstantInt(value) && LLVMGetIntTypeWidth(LLVMTypeOf(value)) == 32) {
        *result = (int32_t)LLVMConstIntGetSExtValue(value);
        return 1;
    }
    for (unsigned i = 0; i < LLVMCountParams(function); ++i) {
        if (value == LLVMGetParam(function, i) && i <= INT32_MAX) {
            *result = (int32_t)i;
            return 2;
        }
    }
    return 0;
}

static int summarize(Module module) {
    size_t length = 0;
    for (Value f = LLVMGetFirstFunction(module); f; f = LLVMGetNextFunction(f)) {
        int32_t value;
        if (return_proof(f, &value)) {
            size_t name_length;
            LLVMGetValueName2(f, &name_length);
            if (length > SIZE_MAX - 9 || name_length > UINT32_MAX ||
                name_length > SIZE_MAX - length - 9)
                return reply(1, "oversized proof", 15);
            length += 9 + name_length;
        }
    }
    char *data = malloc(length ? length : 1);
    if (!data)
        return reply(1, "out of memory", 13);
    char *cursor = data;
    for (Value f = LLVMGetFirstFunction(module); f; f = LLVMGetNextFunction(f)) {
        int32_t value;
        unsigned kind = return_proof(f, &value);
        if (kind) {
            size_t size;
            const char *name = LLVMGetValueName2(f, &size);
            uint32_t name_length = (uint32_t)size;
            *cursor++ = (char)kind;
            memcpy(cursor, &value, 4);
            memcpy(cursor + 4, &name_length, 4);
            memcpy(cursor + 8, name, size);
            cursor += 8 + size;
        }
    }
    int sent = reply(2, data, length);
    free(data);
    return sent;
}

static int emit(Machine machine, const char *pipeline, int summary, const char *ir, size_t size) {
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
        } else if (summary) {
            sent = summarize(module);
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
    if (argc != 3 && (argc != 4 || strcmp(argv[3], "summary"))) {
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
        if (!ir || fread(ir, 1, length, stdin) != length ||
            !emit(machine, pipeline, argc == 4, ir, length)) {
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
