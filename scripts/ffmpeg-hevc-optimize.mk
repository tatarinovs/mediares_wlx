# Included after FFmpeg's Makefile by the CLANG64 d3d11-lto profile.
mediares_hevc_objects := $(patsubst $(SRC_PATH)/%.c,%.o,$(wildcard $(SRC_PATH)/libavcodec/hevc/*.c))
$(mediares_hevc_objects): private ECFLAGS += -O3
# Changing these flags must also rebuild the HEVC objects in an existing build tree.
$(mediares_hevc_objects): $(lastword $(MAKEFILE_LIST))
