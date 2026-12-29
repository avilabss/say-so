// A small library for the tests. Built once, so that its positions stay the same:
// cc -g1 -O1 -shared -nostdlib -Wl,--build-id=sha1,-z,noseparate-code -fdebug-prefix-map=$PWD=/src -o example.so example.c
__attribute__((noinline)) void stops(int *at) {
    *at = 1;
}

void calls(int *at) {
    stops(at + 1);
    stops(at + 2);
}
