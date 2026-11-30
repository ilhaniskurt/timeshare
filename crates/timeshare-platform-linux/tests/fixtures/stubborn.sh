#!/bin/sh
trap '' TERM; setsid sleep 1000 & sleep 1000 & wait
