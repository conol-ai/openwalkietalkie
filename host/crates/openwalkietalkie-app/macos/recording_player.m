// AVPlayer reads from the file URL as needed, including after a long seek.
#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <math.h>

bool owt_open_transcript(const char *path) {
    NSURL *url = [NSURL fileURLWithFileSystemRepresentation:path isDirectory:NO relativeToURL:nil];
    return [[NSWorkspace sharedWorkspace] openURL:url];
}

void *owt_player_open(const char *path) {
    NSURL *url = [NSURL fileURLWithFileSystemRepresentation:path isDirectory:NO relativeToURL:nil];
    AVPlayer *player = [AVPlayer playerWithURL:url];
    return (__bridge_retained void *)player;
}

void owt_player_close(void *handle) {
    AVPlayer *player = (__bridge_transfer AVPlayer *)handle;
    [player pause];
}

void owt_player_play(void *handle) { [(__bridge AVPlayer *)handle play]; }
void owt_player_pause(void *handle) { [(__bridge AVPlayer *)handle pause]; }

void owt_player_seek(void *handle, int64_t ms) {
    [((__bridge AVPlayer *)handle).currentItem seekToTime:CMTimeMake(ms, 1000)
                            toleranceBefore:kCMTimeZero toleranceAfter:kCMTimeZero
                      completionHandler:^(BOOL finished) { (void)finished; }];
}

// A new item may still be buffering. Its time stays at zero until ready.
int64_t owt_player_position(void *handle) {
    AVPlayer *player = (__bridge AVPlayer *)handle;
    if (player.status == AVPlayerStatusFailed || player.currentItem.status == AVPlayerItemStatusFailed)
        return -1;
    double seconds = CMTimeGetSeconds(player.currentTime);
    return isfinite(seconds) ? MAX(0, llround(seconds * 1000)) : 0;
}
