package main

/*
#cgo LDFLAGS: -L./target/release -lpolkadot_rust_ffi
#include <stdlib.h>

// Forward declarations of our Rust functions
extern long long get_latest_block_number(const char* url);
extern char* get_transactions_by_block(const char* url, long long block_number);
extern void free_string(char* s);
*/
import "C"
import (
 "encoding/json"
 "fmt"
 "os"
 "unsafe"
)

type BlockCase struct {
 Name  string `json:"name"`
 Block int64  `json:"block"`
}

type BlockResult struct {
 Name   string `json:"name"`
 Block  int64  `json:"block"`
 OK     bool   `json:"ok"`
 Result string `json:"result,omitempty"`
 Error  string `json:"error,omitempty"`
}

func main() {
 url := "wss://westend-asset-hub-rpc.polkadot.io"
 fmt.Println("Connecting to:", url)

 cUrl := C.CString(url)
 defer C.free(unsafe.Pointer(cUrl))

 cases := []BlockCase{
  {Name: "多签", Block: 12784475},
  {Name: "多签", Block: 12784642},
  {Name: "batch", Block: 12785418},
  {Name: "batch", Block: 13116706},
  {Name: "普通", Block: 12745378},
  {Name: "普通", Block: 12745205},
  {Name: "bond", Block: 13970346},
  {Name: "提名", Block: 14010233},
  {Name: "设置受益人", Block: 14009796},
  {Name: "unbond", Block: 14028519},
  {Name: "追加", Block: 14009761},
  {Name: "收益提取", Block: 14026118},
  {Name: "本金提取", Block: 14065263},
  {Name: "本金提取", Block: 14373017},
  {Name: "batch", Block: 14067312},
  {Name: "batch", Block: 14068145},
 }

 results := make([]BlockResult, 0, len(cases))
 for _, tc := range cases {
  fmt.Printf("Fetching block %d (%s)...\n", tc.Block, tc.Name)
  cJsonStr := C.get_transactions_by_block(cUrl, C.longlong(tc.Block))
  if cJsonStr == nil {
   results = append(results, BlockResult{
    Name:  tc.Name,
    Block: tc.Block,
    OK:    false,
    Error: "ffi returned nil",
   })
   continue
  }

  goJsonStr := C.GoString(cJsonStr)
  C.free_string(cJsonStr)

  results = append(results, BlockResult{
   Name:   tc.Name,
   Block:  tc.Block,
   OK:     true,
   Result: goJsonStr,
  })
 }

 outputPath := "block_transactions_results.json"
 outputBytes, err := json.MarshalIndent(results, "", "  ")
 if err != nil {
  fmt.Printf("failed to marshal results: %v\n", err)
  os.Exit(1)
 }

 if err := os.WriteFile(outputPath, outputBytes, 0o644); err != nil {
  fmt.Printf("failed to write file %s: %v\n", outputPath, err)
  os.Exit(1)
 }

 fmt.Printf("Done. Wrote %d block results to %s\n", len(results), outputPath)
}