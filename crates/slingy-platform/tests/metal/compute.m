// Fixed macOS trial. This helper accepts no shader source or project commands.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

enum { Count = 4096, Bytes = Count * sizeof(uint32_t) };

static bool denied(void) {
    return errno == EACCES || errno == EPERM;
}

static bool check_file(const char *path, int flags, bool restricted) {
    int fd = open(path, flags, 0600);
    if (fd < 0) return restricted && denied();
    close(fd);
    if (flags & O_CREAT) unlink(path);
    return !restricted;
}

static bool check_socket(const struct sockaddr *address, bool restricted) {
    int fd = socket(address->sa_family, SOCK_STREAM, 0);
    if (fd < 0) return restricted && denied();
    int rc = connect(fd, address, address->sa_len);
    bool ok = restricted ? (rc < 0 && denied()) : (rc == 0);
    close(fd);
    return ok;
}

static int run(char **args) {
    bool restricted = strcmp(args[1], "control") != 0;
    const char *input = args[2], *output = args[3];
    uint32_t values[Count];
    int fd = open(input, O_RDONLY);
    if (fd < 0 || read(fd, values, Bytes) != Bytes) return 10;
    close(fd);

    id<MTLDevice> device = MTLCreateSystemDefaultDevice();
    if (!device) return 20;
    id<MTLCommandQueue> queue = [device newCommandQueue];
    if (!queue) return 21;
    NSString *source = @"#include <metal_stdlib>\n"
        "using namespace metal;\n"
        "kernel void transform(device const uint *x [[buffer(0)]],"
        "                      device uint *y [[buffer(1)]],"
        "                      uint i [[thread_position_in_grid]]) {"
        "    y[i] = x[i] * 3u + i + 7u;"
        "}";
    id<MTLLibrary> library = [device newLibraryWithSource:source options:nil error:NULL];
    if (!library) return 22;
    id<MTLFunction> kernel = [library newFunctionWithName:@"transform"];
    if (!kernel) return 23;
    id<MTLComputePipelineState> pipeline =
        [device newComputePipelineStateWithFunction:kernel error:NULL];
    if (!pipeline) return 24;
    id<MTLBuffer> x = [device newBufferWithBytes:values length:Bytes options:MTLResourceStorageModeShared];
    id<MTLBuffer> y = [device newBufferWithLength:Bytes options:MTLResourceStorageModeShared];
    if (!x || !y) return 25;
    memset(y.contents, 0xff, Bytes);
    id<MTLCommandBuffer> command = [queue commandBuffer];
    id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
    if (!encoder) return 26;
    [encoder setComputePipelineState:pipeline];
    [encoder setBuffer:x offset:0 atIndex:0];
    [encoder setBuffer:y offset:0 atIndex:1];
    [encoder dispatchThreads:MTLSizeMake(Count, 1, 1)
        threadsPerThreadgroup:MTLSizeMake(pipeline.threadExecutionWidth, 1, 1)];
    [encoder endEncoding];
    [command commit];
    [command waitUntilCompleted];
    if (command.status != MTLCommandBufferStatusCompleted || command.error) return 27;

    // Exercise the restrictions in the same process after the GPU work.
    if (!check_file(input, O_WRONLY, restricted)) return 30;
    if (!check_file(args[4], O_RDONLY, restricted)) return 31;
    if (!check_file(args[5], O_WRONLY | O_CREAT | O_EXCL, restricted)) return 32;
    struct sockaddr_in tcp = {
        .sin_len = sizeof(tcp), .sin_family = AF_INET,
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK), .sin_port = htons(atoi(args[6]))
    };
    if (!check_socket((const struct sockaddr *)&tcp, restricted)) return 33;
    struct sockaddr_un local = { .sun_len = sizeof(local), .sun_family = AF_UNIX };
    if (strlcpy(local.sun_path, args[7], sizeof(local.sun_path)) >= sizeof(local.sun_path)) return 34;
    if (!check_socket((const struct sockaddr *)&local, restricted)) return 35;

    fd = open(output, O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (fd < 0 || write(fd, y.contents, Bytes) != Bytes || close(fd)) return 40;
    // The harness compares device identities privately, never in logs.
    uint64_t identity = device.registryID;
    if (!identity || write(STDOUT_FILENO, &identity, sizeof(identity)) != sizeof(identity)) return 41;
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 8) return 1;
    @autoreleasepool {
        return run(argv);
    }
}
