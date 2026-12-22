# Local environment of rastro (contract §8, D12, D13): OpenTofu 1.13.11 with kreuzwerker/docker
# 4.7.0 against the local Docker daemon. No docker_image resources: containers reference their
# images by tag, and `scripts/env.py up` pulls or builds them before `tofu apply`.

terraform {
  required_version = "= 1.13.11"

  required_providers {
    docker = {
      source  = "kreuzwerker/docker"
      version = "= 4.7.0"
    }
  }
}

provider "docker" {}
