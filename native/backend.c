/* SPDX-License-Identifier: GPL-3.0-or-later */
#include "healthy.h"
#include "common.h"

static ec_t ec;
static hy_t table = { .ec = &ec, .gap = IO_GAP };

int ux_open(void)
{
    return ec_open(&ec, CMD_PORT, DATA_PORT, false);
}

int ux_version(void)
{
    uint8_t value;
    return hy_version(&table, &value) ? -1 : value;
}

int ux_count(void)
{
    uint8_t value;
    return hy_read(&table, REG_FAN_COUNT, &value) ? -1 : value;
}

int ux_mode(void)
{
    uint8_t value;
    return hy_read(&table, REG_TEST_MODE, &value) ? -1 : value;
}

int ux_set_mode(uint8_t manual)
{
    return hy_write(&table, REG_TEST_MODE, manual);
}

int ux_duty(int channel)
{
    uint8_t value;
    return hy_select(&table, channel) || hy_read(&table, REG_PWM_DUTY, &value) ? -1 : value;
}

int ux_set_duty(int channel, uint8_t duty)
{
    if (hy_select(&table, channel))
        return -1;
    return hy_write(&table, REG_PWM_DUTY, duty);
}
