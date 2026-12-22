variable "repo_root" {
  description = "Absolute path of the repository; bind mounts are built from it."
  type        = string

  validation {
    condition     = startswith(var.repo_root, "/")
    error_message = "repo_root must be an absolute path."
  }
}

variable "symbol_cache_bytes" {
  description = "RASTRO_SYMBOL_CACHE_BYTES of the rastro container; 0 disables the cache (D07)."
  type        = number
  default     = 1073741824

  validation {
    condition     = var.symbol_cache_bytes >= 0 && floor(var.symbol_cache_bytes) == var.symbol_cache_bytes
    error_message = "symbol_cache_bytes must be a non-negative integer."
  }
}
