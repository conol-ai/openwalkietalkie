// A sparse 24-hour recorder WAV exercises AVFoundation beyond the 2 GiB boundary.
#import <Foundation/Foundation.h>
#import <assert.h>
#import <stdint.h>
#import <unistd.h>

void *owt_player_open(const char *);
void owt_player_close(void *);
void owt_player_play(void *);
void owt_player_pause(void *);
void owt_player_seek(void *, int64_t);
int64_t owt_player_position(void *);

static void waitForPosition(void *player, int64_t target) {
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:15];
    while (owt_player_position(player) < target && [deadline timeIntervalSinceNow] > 0)
        [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
    assert(owt_player_position(player) >= target);
}

int main(void) {
    @autoreleasepool {
        NSString *name = [NSUUID.UUID.UUIDString stringByAppendingPathExtension:@"wav"];
        NSString *path = [NSTemporaryDirectory() stringByAppendingPathComponent:name];
        const uint32_t bytes = 24u * 3600 * 16000 * 2, riffSize = bytes + 36;
        unsigned char header[44] = {
            'R','I','F','F',0,0,0,0,'W','A','V','E','f','m','t',' ',16,0,0,0,
            1,0,1,0,0x80,0x3e,0,0,0,0x7d,0,0,2,0,16,0,'d','a','t','a',0,0,0,0
        };
        memcpy(header + 4, &riffSize, sizeof riffSize);
        memcpy(header + 40, &bytes, sizeof bytes);
        FILE *file = fopen(path.fileSystemRepresentation, "wb");
        assert(file && fwrite(header, 1, sizeof header, file) == sizeof header);
        assert(fflush(file) == 0 && ftruncate(fileno(file), (off_t)bytes + 44) == 0);
        assert(fclose(file) == 0);

        void *player = owt_player_open(path.fileSystemRepresentation);
        assert(player);
        int64_t nearEnd = 24LL * 3600 * 1000 - 2000;
        owt_player_seek(player, nearEnd);
        waitForPosition(player, nearEnd - 1);
        owt_player_play(player);
        waitForPosition(player, nearEnd + 100);
        owt_player_pause(player);
        owt_player_seek(player, 1000);
        NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:15];
        while (llabs(owt_player_position(player) - 1000) > 1 && [deadline timeIntervalSinceNow] > 0)
            [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
        assert(llabs(owt_player_position(player) - 1000) <= 1);
        owt_player_close(player);
        assert(unlink(path.fileSystemRepresentation) == 0);
        puts("24-hour WAV: seek, play, pause and backward seek passed");
    }
}
